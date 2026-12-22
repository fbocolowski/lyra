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

use client::{Client, NowPlaying, ScrobbleReport};
use clock::{Clock, SystemClock};
use error::FailureDisposition;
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

/// Session details returned by [`Scrobbler::finish_auth_with_user`].
///
/// `Debug` redacts the session key.
#[derive(Clone, PartialEq, Eq)]
pub struct AuthSession {
    pub key: String,
    pub username: Option<String>,
}

impl std::fmt::Debug for AuthSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuthSession")
            .field("key", &redact(&self.key))
            .field("username", &self.username)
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
    /// Always acquire `session` before `runtime` whenever both locks are needed.
    session: Mutex<SessionState>,
    client: Client,
    queue_path: PathBuf,
    clock: Arc<dyn Clock>,
    runtime: Mutex<Runtime>,
    /// Serialises [`Scrobbler::flush`] so two workers cannot submit the same batch.
    flush_lock: Mutex<()>,
}

#[derive(Clone, Default)]
struct SessionState {
    key: Option<String>,
    generation: u64,
}

struct Runtime {
    play: lyra_core::play::PlayTracker,
    queue: QueueFile,
    /// Set on error 9. Cleared by [`Scrobbler::finish_auth`]. Not persisted: a new process
    /// (possibly with a new key) may try once.
    session_invalid: bool,
    /// Set on permanent API key / signature errors (10, 13, 26) to halt infinite retries.
    permanent_error: Option<String>,
    /// Cumulative scrobbles accepted by Last.fm in this session.
    accepted_count: u64,
    /// Cumulative scrobbles reported as ignored by Last.fm in this session.
    ignored_count: u64,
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
        Self::with_queue_path(cfg, session_key, default_queue_path())
    }

    /// Like [`Self::new`], storing the offline queue at `queue_path` instead of the default
    /// state file. Useful for isolated tests.
    pub fn with_queue_path(
        cfg: ScrobbleConfig,
        session_key: Option<String>,
        queue_path: PathBuf,
    ) -> Self {
        Self::with_options(
            cfg,
            session_key,
            BuildOptions {
                api_base: client::DEFAULT_API_BASE.to_string(),
                queue_path,
                clock: Arc::new(SystemClock),
            },
        )
    }

    pub(crate) fn with_options(
        cfg: ScrobbleConfig,
        session_key: Option<String>,
        opts: BuildOptions,
    ) -> Self {
        let key = session_key.filter(|key| !key.is_empty());
        let generation = u64::from(key.is_some());
        let queue = queue::load(&opts.queue_path);
        let client = Client::new(opts.api_base, cfg.api_key.clone(), cfg.api_secret.clone());
        Self {
            inner: Arc::new(Inner {
                config: cfg,
                session: Mutex::new(SessionState { key, generation }),
                client,
                queue_path: opts.queue_path,
                clock: opts.clock,
                runtime: Mutex::new(Runtime {
                    play: Default::default(),
                    queue,
                    session_invalid: false,
                    permanent_error: None,
                    accepted_count: 0,
                    ignored_count: 0,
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
        self.finish_auth_with_user(token).map(|session| session.key)
    }

    /// Like [`Self::finish_auth`], also returning the Last.fm username reported in the
    /// `auth.getSession` response when present.
    ///
    /// The session key is never logged.
    pub fn finish_auth_with_user(&self, token: &str) -> Result<AuthSession, ScrobbleError> {
        if token.is_empty() {
            return Err(ScrobbleError::Other("missing auth token".into()));
        }
        let (key, username) = self.inner.client.get_session_with_user(token)?;
        {
            let mut session = lock(&self.inner.session);
            session.key = Some(key.clone());
            session.generation = session.generation.wrapping_add(1);
            let mut runtime = lock(&self.inner.runtime);
            runtime.session_invalid = false;
            runtime.permanent_error = None;
            let backoff_dirty = runtime.queue.attempt != 0 || runtime.queue.next_attempt_unix != 0;
            runtime.queue.attempt = 0;
            runtime.queue.next_attempt_unix = 0;
            if backoff_dirty {
                self.save_queue(&runtime.queue);
            }
        }
        Ok(AuthSession { key, username })
    }

    /// Whether a non-empty Last.fm session key is currently held by this scrobbler.
    pub fn is_signed_in(&self) -> bool {
        self.active_session().is_some()
    }

    /// Whether Last.fm rejected the stored session key (error 9) and re-authorisation is needed.
    pub fn session_invalid(&self) -> bool {
        lock(&self.inner.runtime).session_invalid
    }

    /// Permanent Last.fm API credential error (codes 10, 13, 26) that halted automatic retries.
    pub fn permanent_error(&self) -> Option<String> {
        lock(&self.inner.runtime).permanent_error.clone()
    }

    /// Number of plays currently waiting in the offline scrobble queue.
    pub fn queued_count(&self) -> usize {
        lock(&self.inner.runtime).queue.scrobbles.len()
    }

    /// Cumulative number of scrobbles accepted by Last.fm during this session.
    pub fn accepted_count(&self) -> u64 {
        lock(&self.inner.runtime).accepted_count
    }

    /// Cumulative number of scrobbles ignored by Last.fm during this session.
    pub fn ignored_count(&self) -> u64 {
        lock(&self.inner.runtime).ignored_count
    }

    /// Clears the in-memory session key, invalid-session hold, and queued offline scrobbles
    /// (both in memory and on disk) so one user's queued plays are never submitted to a
    /// different user who signs in next.
    pub fn sign_out(&self) {
        let mut session = lock(&self.inner.session);
        session.key = None;
        session.generation = session.generation.wrapping_add(1);
        let mut runtime = lock(&self.inner.runtime);
        runtime.session_invalid = false;
        runtime.permanent_error = None;
        runtime.accepted_count = 0;
        runtime.ignored_count = 0;
        runtime.now_playing_key = None;
        runtime.now_playing_unix = 0;
        runtime.play = Default::default();
        runtime.queue = QueueFile::default();
        self.save_queue(&runtime.queue);
    }

    /// Returns the configured Last.fm API credentials (`Debug` redacts both fields).
    pub fn config(&self) -> &ScrobbleConfig {
        &self.inner.config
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
        let Some(session) = self.active_session() else {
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
        let Some(track) =
            track.filter(|t| !t.artist.trim().is_empty() && !t.title.trim().is_empty())
        else {
            lock(&self.inner.runtime).play = Default::default();
            return;
        };
        let now = self.inner.clock.instant();
        let unix = self.inner.clock.unix_secs();
        let mut runtime = lock(&self.inner.runtime);
        let fresh = play::observe(&mut runtime.play, Some(track), status, now, unix);
        if let Some(item) = fresh {
            self.enqueue(&mut runtime, item);
        }
    }

    fn active_session(&self) -> Option<String> {
        lock(&self.inner.session)
            .key
            .clone()
            .filter(|key| !key.is_empty())
    }

    fn active_session_with_gen(&self) -> Option<(String, u64)> {
        let state = lock(&self.inner.session);
        let key = state.key.clone().filter(|k| !k.is_empty())?;
        Some((key, state.generation))
    }

    fn save_queue(&self, queue: &QueueFile) {
        if let Err(err) = queue::save(&self.inner.queue_path, queue) {
            log::warn!("scrobble queue save failed: {err}");
        }
    }

    fn enqueue(&self, runtime: &mut Runtime, item: queue::QueuedScrobble) {
        if queue::push(&mut runtime.queue, item) {
            log::debug!(
                "queued a scrobble ({} waiting)",
                runtime.queue.scrobbles.len()
            );
            self.save_queue(&runtime.queue);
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

    /// Like [`Self::flush`], bypassing any pending retry backoff window (for an explicit user
    /// "Sync now" action). Still a no-op when signed out or while [`Self::session_invalid`] or a
    /// permanent API key error is set.
    pub fn flush_now(&self) {
        let _guard = lock(&self.inner.flush_lock);
        {
            let mut runtime = lock(&self.inner.runtime);
            if !runtime.session_invalid
                && runtime.permanent_error.is_none()
                && runtime.queue.next_attempt_unix != 0
            {
                runtime.queue.next_attempt_unix = 0;
            }
        }
        while self.flush_batch() {}
    }

    /// Returns whether another batch may be waiting after a successful submit or permanent drop.
    fn flush_batch(&self) -> bool {
        let Some((session, session_gen)) = self.active_session_with_gen() else {
            log::debug!("scrobble flush skipped: not signed in");
            return false;
        };
        let now = self.inner.clock.unix_secs();
        let (batch, expired) = {
            let mut runtime = lock(&self.inner.runtime);
            if runtime.session_invalid || runtime.permanent_error.is_some() {
                return false;
            }
            let expired = queue::drop_expired(&mut runtime.queue, now);
            if runtime.queue.next_attempt_unix > now || runtime.queue.scrobbles.is_empty() {
                if expired {
                    self.save_queue(&runtime.queue);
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
            Ok(report) => self.commit_batch(session_gen, &session, &batch, &report),
            Err(err) => {
                log::warn!("scrobble submit failed: {err}");
                self.note_failure(session_gen, &session, &batch, &err, expired)
            }
        }
    }

    fn commit_batch(
        &self,
        attempted_gen: u64,
        attempted_session: &str,
        batch: &[queue::QueuedScrobble],
        report: &ScrobbleReport,
    ) -> bool {
        if report.ignored > 0 {
            let detail = if report.ignored_reasons.is_empty() {
                String::new()
            } else {
                format!(": {}", report.ignored_reasons.join("; "))
            };
            log::warn!(
                "last.fm ignored {} of {} scrobble(s) (accepted {}){detail}",
                report.ignored,
                batch.len(),
                report.accepted
            );
        }
        let session = lock(&self.inner.session);
        if session.generation != attempted_gen || session.key.as_deref() != Some(attempted_session)
        {
            log::debug!("ignoring scrobble commit from superseded session");
            return false;
        }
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
        runtime.accepted_count = runtime.accepted_count.saturating_add(report.accepted);
        runtime.ignored_count = runtime.ignored_count.saturating_add(report.ignored);
        let more = !runtime.queue.scrobbles.is_empty();
        self.save_queue(&runtime.queue);
        more
    }

    fn note_failure(
        &self,
        attempted_gen: u64,
        attempted_session: &str,
        batch: &[queue::QueuedScrobble],
        err: &ScrobbleError,
        expired: bool,
    ) -> bool {
        let session = lock(&self.inner.session);
        if session.generation != attempted_gen || session.key.as_deref() != Some(attempted_session)
        {
            log::debug!("ignoring scrobble failure from superseded session");
            return false;
        }
        let mut runtime = lock(&self.inner.runtime);
        match error::disposition(err) {
            FailureDisposition::InvalidSession => {
                // Hold in this process until re-auth. Do not persist the hold, so a restart
                // with a replacement key can flush.
                runtime.session_invalid = true;
                if expired {
                    self.save_queue(&runtime.queue);
                }
                false
            }
            FailureDisposition::DropBatch => {
                log::warn!(
                    "dropping {} scrobble(s) permanently rejected by Last.fm ({err})",
                    batch.len()
                );
                let keys: std::collections::HashSet<&str> =
                    batch.iter().map(|item| item.key.as_str()).collect();
                runtime
                    .queue
                    .scrobbles
                    .retain(|item| !keys.contains(item.key.as_str()));
                runtime.queue.attempt = 0;
                runtime.queue.next_attempt_unix = 0;
                let more = !runtime.queue.scrobbles.is_empty();
                self.save_queue(&runtime.queue);
                more
            }
            FailureDisposition::PermanentKeyError => {
                log::error!("last.fm API credential error, halting scrobble retries: {err}");
                runtime.permanent_error = Some(err.to_string());
                let dirty =
                    expired || runtime.queue.attempt != 0 || runtime.queue.next_attempt_unix != 0;
                runtime.queue.attempt = 0;
                runtime.queue.next_attempt_unix = 0;
                if dirty {
                    self.save_queue(&runtime.queue);
                }
                false
            }
            FailureDisposition::Retry { rate_limited } => {
                let now = self.inner.clock.unix_secs();
                let wait = queue::backoff_secs(runtime.queue.attempt, rate_limited);
                runtime.queue.attempt = runtime.queue.attempt.saturating_add(1);
                runtime.queue.next_attempt_unix = now.saturating_add(wait);
                self.save_queue(&runtime.queue);
                false
            }
        }
    }
}

impl std::fmt::Debug for Scrobbler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let signed_in = lock(&self.inner.session)
            .key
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
