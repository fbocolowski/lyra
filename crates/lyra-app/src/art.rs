//! Artwork: fetched via a bounded worker pool over a shared pooled `ureq::Agent` (or local
//! downloads / mock catalog), decoded off the UI thread, and kept as Rune `Pixels` in a small
//! LRU with each image's dominant colours. Mock mode has no remote images; views draw a gradient
//! placeholder from `Artwork::bg_color` (see `ui::art`).

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::Duration;

use lyra_core::Artwork;
use rune::Pixels;

use crate::backend::Backend;
use crate::theme::Palette;

/// Card and row artwork, in pixels (2× a 180 pt card).
pub const SMALL: u32 = 360;
/// Heroes and full-screen Now Playing.
pub const LARGE: u32 = 600;
const CAP: usize = 96;
/// Upper bound on decoded RGBA pixel memory kept in RAM (~48 MiB).
const MAX_BYTES: usize = 48 * 1024 * 1024;
/// Hard ceiling on concurrent artwork download & decode worker threads / HTTP sockets.
pub const MAX_CONCURRENT_FETCHES: usize = 8;
/// Maximum pending artwork requests buffered in the priority queue before oldest thumbnails drop.
pub const MAX_QUEUED_FETCHES: usize = 256;
/// Idle artwork worker threads retire after this window so an idle app holds zero worker threads.
const WORKER_IDLE_EXIT: Duration = Duration::from_secs(15);
/// Maximum encoded artwork payload accepted over HTTP (10 MiB, matching `lyra-apple`).
const MAX_IMAGE_BYTES: u64 = 10 * 1024 * 1024;
/// Maximum manual HTTPS redirects followed per artwork request.
const MAX_REDIRECTS: usize = 4;
const ART_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

pub struct Art {
    pub px: Pixels,
    pub palette: Palette,
    bytes: usize,
}

/// A decoded image, built on a worker and turned into `Pixels` on the UI thread.
pub struct Decoded {
    side: u32,
    rgba: Vec<u8>,
    palette: Palette,
}

#[derive(Default)]
enum Slot {
    #[default]
    Empty,
    Loading,
    Ready(Art),
    Missing,
}

#[derive(Default)]
struct Entry {
    small: Slot,
    large: Slot,
}

impl Entry {
    fn slot(&self, large: bool) -> &Slot {
        if large { &self.large } else { &self.small }
    }
    fn slot_mut(&mut self, large: bool) -> &mut Slot {
        if large {
            &mut self.large
        } else {
            &mut self.small
        }
    }
    fn best(&self) -> Option<&Art> {
        match (&self.large, &self.small) {
            (Slot::Ready(a), _) | (_, Slot::Ready(a)) => Some(a),
            _ => None,
        }
    }
    fn bytes(&self) -> usize {
        let size = |s: &Slot| match s {
            Slot::Ready(a) => a.bytes,
            _ => 0,
        };
        size(&self.small) + size(&self.large)
    }
}

#[derive(Default)]
pub struct ArtCache {
    /// Keyed by `Artwork::url_template` so lookups need zero string formatting or allocation.
    map: HashMap<String, Entry>,
    /// Finished entries, least recently requested first.
    order: VecDeque<String>,
    /// Total decoded RGBA bytes currently held across all entries.
    bytes: usize,
}

impl ArtCache {
    /// Marks `template` at size `px` as wanted. True when the caller should fetch it; a repeat
    /// request for a ready image only refreshes its place in the LRU.
    pub fn claim(&mut self, template: &str, px: u32) -> bool {
        let large = px >= LARGE;
        if let Some(entry) = self.map.get_mut(template) {
            // Never downgrade: if the large variant is already ready, satisfy small requests too.
            if !large && matches!(entry.large, Slot::Ready(_)) {
                touch_order(&mut self.order, template);
                return false;
            }
            return match entry.slot(large) {
                Slot::Empty => {
                    *entry.slot_mut(large) = Slot::Loading;
                    true
                }
                Slot::Ready(_) => {
                    touch_order(&mut self.order, template);
                    false
                }
                Slot::Loading | Slot::Missing => false,
            };
        }
        let mut entry = Entry::default();
        *entry.slot_mut(large) = Slot::Loading;
        self.map.insert(template.to_string(), entry);
        true
    }

    pub fn finish(&mut self, template: String, px: u32, decoded: Option<Decoded>) {
        let large = px >= LARGE;
        // A slow thumbnail may finish after its large replacement.
        if !large
            && self
                .map
                .get(&template)
                .is_some_and(|e| matches!(e.large, Slot::Ready(_)))
        {
            return;
        }
        let slot = decoded.map_or(Slot::Missing, |d| {
            let bytes = d.rgba.len();
            let px = Pixels::new();
            px.set(d.side, d.side, d.rgba);
            Slot::Ready(Art {
                px,
                palette: d.palette,
                bytes,
            })
        });
        let entry = self.map.entry(template.clone()).or_default();
        let before = entry.bytes();
        // Once the large image is ready, release the smaller buffer (~518 KB) immediately.
        if large && matches!(slot, Slot::Ready(_)) {
            entry.small = Slot::Empty;
        }
        *entry.slot_mut(large) = slot;
        self.bytes = self.bytes.saturating_sub(before) + entry.bytes();
        // A failed fetch used to stay in the map forever and not count toward the cap.
        // Remembering it lets a later visit retry once the failure has been evicted,
        // and a second finish of the same cover cannot evict the image it just stored.
        remember(&mut self.order, &mut self.map, &mut self.bytes, template);
    }

    /// The best decoded image for `art`, large first. Zero allocations.
    pub fn get(&self, art: Option<&Artwork>) -> Option<&Art> {
        let art = art.filter(|a| !a.url_template.is_empty())?;
        self.map.get(&art.url_template)?.best()
    }

    /// The palette to tint with: the image's own colours once decoded, Apple's hints before.
    pub fn palette(&self, art: Option<&Artwork>) -> Palette {
        self.get(art)
            .map(|a| a.palette)
            .unwrap_or_else(|| Palette::from_artwork(art))
    }

    /// Clears cached `Missing` slots so artwork skipped while in Offline Mode can load online.
    pub fn clear_missing(&mut self) {
        self.map.retain(|_, entry| {
            if matches!(entry.small, Slot::Missing) {
                entry.small = Slot::Empty;
            }
            if matches!(entry.large, Slot::Missing) {
                entry.large = Slot::Empty;
            }
            !matches!((&entry.small, &entry.large), (Slot::Empty, Slot::Empty))
        });
        self.order.retain(|key| self.map.contains_key(key));
    }

    /// Releases a `Loading` slot back to `Empty` when its queued request was evicted or cancelled
    /// before starting, so a later visit can claim and fetch it again.
    pub fn cancel(&mut self, template: &str, px: u32) {
        let large = px >= LARGE;
        let remove = if let Some(entry) = self.map.get_mut(template) {
            if matches!(entry.slot(large), Slot::Loading) {
                *entry.slot_mut(large) = Slot::Empty;
            }
            matches!((&entry.small, &entry.large), (Slot::Empty, Slot::Empty))
        } else {
            false
        };
        if remove {
            self.map.remove(template);
            self.order.retain(|key| key != template);
        }
    }
}

fn touch_order(order: &mut VecDeque<String>, key: &str) {
    if let Some(i) = order.iter().position(|u| u == key)
        && let Some(u) = order.remove(i)
    {
        order.push_back(u);
    }
}

fn remember(
    order: &mut VecDeque<String>,
    map: &mut HashMap<String, Entry>,
    total_bytes: &mut usize,
    key: String,
) {
    order.retain(|existing| existing != &key);
    order.push_back(key);
    while order.len() > CAP || (order.len() > 1 && *total_bytes > MAX_BYTES) {
        let Some(old) = order.pop_front() else {
            break;
        };
        if let Some(removed) = map.remove(&old) {
            *total_bytes = total_bytes.saturating_sub(removed.bytes());
        }
    }
}

// ── Shared HTTP agent & bounded artwork download pool ───────────────────────

fn build_agent(https_only: bool) -> ureq::Agent {
    let mut cfg = ureq::Agent::config_builder()
        .https_only(https_only)
        .http_status_as_error(false)
        .max_redirects(0)
        .max_idle_connections(16)
        .max_idle_connections_per_host(MAX_CONCURRENT_FETCHES)
        .max_idle_age(Duration::from_secs(30))
        .timeout_resolve(Some(Duration::from_secs(4)))
        .timeout_connect(Some(Duration::from_secs(5)))
        .timeout_send_request(Some(Duration::from_secs(10)))
        .timeout_recv_response(Some(Duration::from_secs(12)))
        .timeout_global(Some(Duration::from_secs(20)));
    if https_only {
        cfg = cfg.proxy(crate::setup::env_proxy());
    }
    cfg.build().into()
}

/// Process-wide HTTP agent dedicated to artwork downloads so TCP+TLS connections to Apple's CDN
/// (`is1-ssl.mzstatic.com`, `store-*.blobstore.apple.com`) are reused across workers without
/// competing with `lyra-apple`'s API connection pool.
fn artwork_agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| build_agent(true))
}

fn is_safe_https_url(url: &str) -> bool {
    let url = url.trim();
    if url.is_empty() || url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return false;
    }
    let Ok(uri) = url.parse::<ureq::http::Uri>() else {
        return false;
    };
    if uri.scheme_str() != Some("https") {
        return false;
    }
    let Some(authority) = uri.authority() else {
        return false;
    };
    !authority.as_str().contains('@') && !authority.host().is_empty()
}

fn resolve_redirect(base: &str, location: &str) -> Option<String> {
    let location = location.trim();
    if location.is_empty()
        || location
            .chars()
            .any(|c| c.is_control() || c.is_whitespace())
    {
        return None;
    }
    if location.starts_with("https://") || location.starts_with("http://") {
        return Some(location.to_string());
    }
    let base_uri = base.parse::<ureq::http::Uri>().ok()?;
    let scheme = base_uri.scheme_str()?;
    let authority = base_uri.authority()?;
    if location.starts_with("//") {
        return Some(format!("{scheme}:{location}"));
    }
    if location.starts_with('/') {
        return Some(format!("{scheme}://{authority}{location}"));
    }
    let base_path = base_uri.path();
    let dir = match base_path.rfind('/') {
        Some(idx) => &base_path[..=idx],
        None => "/",
    };
    Some(format!("{scheme}://{authority}{dir}{location}"))
}

fn fetch_http_bytes(
    agent: &ureq::Agent,
    start_url: &str,
    allow: impl Fn(&str) -> bool,
) -> Option<Vec<u8>> {
    if !allow(start_url) {
        return None;
    }
    let mut url = start_url.to_string();
    for _ in 0..=MAX_REDIRECTS {
        let mut response = agent
            .get(&url)
            .header("User-Agent", ART_USER_AGENT)
            .call()
            .ok()?;
        let status = response.status().as_u16();
        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            let location = response
                .headers()
                .get("location")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_string();
            let _ = response
                .body_mut()
                .with_config()
                .limit(64 * 1024)
                .read_to_vec();
            let next = resolve_redirect(&url, &location)?;
            if !allow(&next) {
                return None;
            }
            url = next;
            continue;
        }
        if !(200..300).contains(&status) {
            let _ = response
                .body_mut()
                .with_config()
                .limit(16 * 1024)
                .read_to_vec();
            return None;
        }
        return response
            .body_mut()
            .with_config()
            .limit(MAX_IMAGE_BYTES)
            .read_to_vec()
            .ok();
    }
    None
}

fn local_artwork_bytes(be: &Backend, template: &str, check_downloads: bool) -> Option<Vec<u8>> {
    #[cfg(feature = "real")]
    if check_downloads && !be.mock {
        return lyra_player::download_store()
            .ok()
            .and_then(|store| store.artwork(template));
    }
    let _ = (be, template, check_downloads);
    None
}

/// Parameters for one queued artwork download & decode job.
pub struct ArtRequest {
    pub template: String,
    pub url: String,
    pub px: u32,
    pub check_downloads: bool,
    pub offline_mode: bool,
}

/// Result of submitting a job to [`ArtLoader::enqueue`].
#[derive(Debug, Default)]
pub struct EnqueueOutcome {
    /// True when the job entered the pending queue; false when deduplicated against an existing
    /// queued/in-flight job or rejected because the pool is closing/full of higher-priority work.
    pub accepted: bool,
    /// Pending `(template, px)` jobs evicted from the queue (capacity overflow or `SMALL` ->
    /// `LARGE` upgrade) whose `Loading` slots should be released via [`ArtCache::cancel`].
    pub evicted: Vec<(String, u32)>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct FetchKey {
    template: String,
    large: bool,
}

type DoneCallback = Box<dyn FnOnce(String, u32, Option<Decoded>) + Send>;
type FetchRunner =
    Arc<dyn Fn(&ArtRequest, Option<&Backend>, bool) -> Option<Decoded> + Send + Sync>;

struct QueuedJob {
    key: FetchKey,
    req: ArtRequest,
    be: Option<Backend>,
    on_done: DoneCallback,
}

struct PoolState {
    /// High-priority queue (`px >= LARGE`: Now Playing and page heroes). Popped LIFO first.
    high: VecDeque<QueuedJob>,
    /// Normal-priority queue (`px < LARGE`: cards, rows, sidebar icons). Popped LIFO when `high`
    /// is empty so currently visible covers load ahead of scrolled-past rows.
    normal: VecDeque<QueuedJob>,
    /// Keys currently waiting in `high` or `normal` for O(1) deduplication.
    queued: HashSet<FetchKey>,
    /// Keys currently executing on a worker thread for O(1) deduplication.
    in_flight: HashSet<FetchKey>,
    workers: usize,
    idle: usize,
    closed: bool,
}

struct ArtPool {
    state: Mutex<PoolState>,
    cond: Condvar,
    max_workers: usize,
    max_queued: usize,
    idle_exit: Duration,
    offline: AtomicBool,
    runner: FetchRunner,
}

impl ArtPool {
    fn lock(&self) -> MutexGuard<'_, PoolState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Bounded artwork download pool with a two-tier priority LIFO queue, deduplication across
/// queued and in-flight requests, and lazy worker retirement.
///
/// Caps concurrent worker threads and HTTP sockets to [`MAX_CONCURRENT_FETCHES`] regardless of
/// how many covers the UI requests in a single frame or rapid scroll burst.
pub struct ArtLoader {
    pool: Arc<ArtPool>,
}

impl Default for ArtLoader {
    fn default() -> Self {
        Self::new(false)
    }
}

impl ArtLoader {
    pub fn new(offline_mode: bool) -> Self {
        Self::with_runner(
            MAX_CONCURRENT_FETCHES,
            MAX_QUEUED_FETCHES,
            WORKER_IDLE_EXIT,
            offline_mode,
            Arc::new(|req, be, offline| match be {
                Some(be) => fetch(
                    be,
                    &req.template,
                    &req.url,
                    req.px,
                    req.check_downloads,
                    offline,
                ),
                None => fetch_with(
                    |_| None,
                    |remote| fetch_http_bytes(artwork_agent(), remote, is_safe_https_url),
                    &req.template,
                    &req.url,
                    req.px,
                    offline,
                ),
            }),
        )
    }

    fn with_runner(
        max_workers: usize,
        max_queued: usize,
        idle_exit: Duration,
        offline_mode: bool,
        runner: FetchRunner,
    ) -> Self {
        Self {
            pool: Arc::new(ArtPool {
                state: Mutex::new(PoolState {
                    high: VecDeque::new(),
                    normal: VecDeque::new(),
                    queued: HashSet::new(),
                    in_flight: HashSet::new(),
                    workers: 0,
                    idle: 0,
                    closed: false,
                }),
                cond: Condvar::new(),
                max_workers: max_workers.max(1),
                max_queued: max_queued.max(1),
                idle_exit,
                offline: AtomicBool::new(offline_mode),
                runner,
            }),
        }
    }

    /// Updates live offline suppression so queued remote requests also skip HTTP when toggled on.
    pub fn set_offline_mode(&self, offline: bool) {
        self.pool.offline.store(offline, Ordering::Relaxed);
    }

    /// Number of normal-priority (`SMALL`) requests currently sitting in the queue.
    pub fn queued_normal_count(&self) -> usize {
        self.pool.lock().normal.len()
    }

    /// Enqueues an artwork fetch into the bounded priority pool.
    ///
    /// - Deduplicates against both in-flight and queued requests (re-requesting a queued item
    ///   refreshes its LIFO recency).
    /// - `LARGE` requests jump ahead of `SMALL` requests and supersede any still-queued `SMALL`
    ///   request for the same template.
    /// - Excess requests beyond `max_queued` evict the oldest `SMALL` request cleanly.
    pub fn enqueue(
        &self,
        req: ArtRequest,
        be: Option<Backend>,
        on_done: impl FnOnce(String, u32, Option<Decoded>) + Send + 'static,
    ) -> EnqueueOutcome {
        let large = req.px >= LARGE;
        let key = FetchKey {
            template: req.template.clone(),
            large,
        };
        let mut evicted = Vec::new();
        let mut dropped_jobs: Vec<QueuedJob> = Vec::new();
        let accepted = {
            let mut s = self.pool.lock();
            if s.closed
                || s.in_flight.contains(&key)
                || (!large
                    && (s.in_flight.contains(&FetchKey {
                        template: req.template.clone(),
                        large: true,
                    }) || s.queued.contains(&FetchKey {
                        template: req.template.clone(),
                        large: true,
                    })))
            {
                // Pool closing, key already in-flight, or a `LARGE` fetch for the same template
                // is already queued/running (which satisfies both sizes once decoded).
                false
            } else if s.queued.contains(&key) {
                let queue = if large { &mut s.high } else { &mut s.normal };
                if let Some(pos) = queue.iter().position(|j| j.key == key)
                    && let Some(existing) = queue.remove(pos)
                {
                    queue.push_back(existing);
                }
                false
            } else {
                // If a `LARGE` request arrives while its `SMALL` counterpart is still waiting in
                // the queue, drop the redundant `SMALL` job so only the `LARGE` cover downloads.
                if large {
                    let small_key = FetchKey {
                        template: req.template.clone(),
                        large: false,
                    };
                    if s.queued.remove(&small_key)
                        && let Some(pos) = s.normal.iter().position(|j| j.key == small_key)
                        && let Some(old) = s.normal.remove(pos)
                    {
                        evicted.push((old.req.template.clone(), old.req.px));
                        dropped_jobs.push(old);
                    }
                }

                // Enforce the bounded queue cap: evict oldest `SMALL` first, never evicting a
                // `LARGE` hero on behalf of a `SMALL` thumbnail.
                let mut reject_incoming = false;
                while s.high.len() + s.normal.len() >= self.pool.max_queued {
                    if let Some(old) = s.normal.pop_front() {
                        s.queued.remove(&old.key);
                        evicted.push((old.req.template.clone(), old.req.px));
                        dropped_jobs.push(old);
                    } else if large {
                        if let Some(old) = s.high.pop_front() {
                            s.queued.remove(&old.key);
                            evicted.push((old.req.template.clone(), old.req.px));
                            dropped_jobs.push(old);
                        } else {
                            break;
                        }
                    } else {
                        reject_incoming = true;
                        break;
                    }
                }

                if reject_incoming {
                    false
                } else {
                    s.queued.insert(key.clone());
                    let job = QueuedJob {
                        key,
                        req,
                        be,
                        on_done: Box::new(on_done),
                    };
                    if large {
                        s.high.push_back(job);
                    } else {
                        s.normal.push_back(job);
                    }

                    let pending = s.high.len() + s.normal.len();
                    let mut started = true;
                    if s.workers < self.pool.max_workers && s.idle < pending {
                        match spawn_worker(&self.pool) {
                            Ok(()) => s.workers += 1,
                            Err(err) => {
                                log::warn!("could not start artwork worker: {err}");
                                if s.workers == 0 {
                                    // No workers exist to drain the job: pop it back out so the
                                    // caller releases `Slot::Loading`.
                                    let popped = if large {
                                        s.high.pop_back()
                                    } else {
                                        s.normal.pop_back()
                                    };
                                    if let Some(job) = popped {
                                        s.queued.remove(&job.key);
                                        dropped_jobs.push(job);
                                    }
                                    started = false;
                                }
                            }
                        }
                    }
                    if started {
                        self.pool.cond.notify_one();
                    }
                    started
                }
            }
        };
        drop(dropped_jobs);
        EnqueueOutcome { accepted, evicted }
    }

    /// Drops queued normal-priority (`SMALL`) requests whose template is not accepted by `keep`,
    /// returning their `(template, px)` pairs so [`ArtCache::cancel`] can reset `Slot::Loading`.
    /// High-priority (`LARGE`) and already in-flight requests are left untouched.
    pub fn cancel_normal_except(&self, keep: impl Fn(&str) -> bool) -> Vec<(String, u32)> {
        let mut dropped_jobs = Vec::new();
        let mut cancelled = Vec::new();
        {
            let mut s = self.pool.lock();
            let mut retained = VecDeque::with_capacity(s.normal.len().min(32));
            while let Some(job) = s.normal.pop_front() {
                if keep(&job.req.template) {
                    retained.push_back(job);
                } else {
                    s.queued.remove(&job.key);
                    cancelled.push((job.req.template.clone(), job.req.px));
                    dropped_jobs.push(job);
                }
            }
            s.normal = retained;
        }
        drop(dropped_jobs);
        cancelled
    }

    /// Drops all pending requests across both priority tiers (e.g. on account switch), returning
    /// their `(template, px)` pairs for [`ArtCache::cancel`].
    pub fn cancel_all_queued(&self) -> Vec<(String, u32)> {
        let mut dropped_jobs = Vec::new();
        let mut cancelled = Vec::new();
        {
            let mut s = self.pool.lock();
            while let Some(job) = s.high.pop_front() {
                s.queued.remove(&job.key);
                cancelled.push((job.req.template.clone(), job.req.px));
                dropped_jobs.push(job);
            }
            while let Some(job) = s.normal.pop_front() {
                s.queued.remove(&job.key);
                cancelled.push((job.req.template.clone(), job.req.px));
                dropped_jobs.push(job);
            }
        }
        drop(dropped_jobs);
        cancelled
    }
}

impl Drop for ArtLoader {
    fn drop(&mut self) {
        let mut dropped = Vec::new();
        {
            let mut s = self.pool.lock();
            s.closed = true;
            dropped.extend(s.high.drain(..));
            dropped.extend(s.normal.drain(..));
            s.queued.clear();
            self.pool.cond.notify_all();
        }
        drop(dropped);
    }
}

fn spawn_worker(pool: &Arc<ArtPool>) -> std::io::Result<()> {
    let pool = Arc::clone(pool);
    std::thread::Builder::new()
        .name("lyra-art".into())
        .spawn(move || worker_loop(pool))
        .map(drop)
}

fn worker_loop(pool: Arc<ArtPool>) {
    struct WorkerGuard(Arc<ArtPool>, bool);
    impl Drop for WorkerGuard {
        fn drop(&mut self) {
            if !self.1 {
                return;
            }
            let mut s = self.0.lock();
            s.workers = s.workers.saturating_sub(1);
            if !s.closed
                && (!s.high.is_empty() || !s.normal.is_empty())
                && s.workers == 0
                && spawn_worker(&self.0).is_ok()
            {
                s.workers += 1;
            }
        }
    }

    let mut guard = WorkerGuard(Arc::clone(&pool), true);
    let mut s = pool.lock();
    loop {
        if s.closed {
            s.workers = s.workers.saturating_sub(1);
            guard.1 = false;
            return;
        }
        // High-priority (`LARGE`) artwork always jumps ahead of queued `SMALL` thumbnails.
        let next = s.high.pop_back().or_else(|| s.normal.pop_back());
        if let Some(job) = next {
            s.queued.remove(&job.key);
            s.in_flight.insert(job.key.clone());
            drop(s);

            let offline = job.req.offline_mode || pool.offline.load(Ordering::Relaxed);
            let decoded = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                (pool.runner)(&job.req, job.be.as_ref(), offline)
            }))
            .unwrap_or_else(|_| {
                log::error!(
                    "artwork worker panicked while fetching {}",
                    job.req.template
                );
                None
            });

            {
                let mut state = pool.lock();
                state.in_flight.remove(&job.key);
            }

            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                (job.on_done)(job.req.template, job.req.px, decoded);
            }));

            s = pool.lock();
            continue;
        }

        s.idle += 1;
        let (next_s, wait) = pool
            .cond
            .wait_timeout(s, pool.idle_exit)
            .unwrap_or_else(|e| e.into_inner());
        s = next_s;
        s.idle = s.idle.saturating_sub(1);

        if s.closed || (wait.timed_out() && s.high.is_empty() && s.normal.is_empty()) {
            s.workers = s.workers.saturating_sub(1);
            guard.1 = false;
            return;
        }
    }
}

/// Worker side: local download store first, then remote HTTP unless `offline_mode` is on.
/// Uses the shared pooled [`artwork_agent`] for real HTTP fetches (and `be.catalog.image` in mock
/// mode so synthetic covers stay in-memory).
pub fn fetch(
    be: &Backend,
    template: &str,
    url: &str,
    side: u32,
    check_downloads: bool,
    offline_mode: bool,
) -> Option<Decoded> {
    fetch_with(
        |tpl| local_artwork_bytes(be, tpl, check_downloads),
        |remote| {
            if be.mock {
                be.catalog.image(remote).ok()
            } else {
                fetch_http_bytes(artwork_agent(), remote, is_safe_https_url)
            }
        },
        template,
        url,
        side,
        offline_mode,
    )
}

pub(crate) fn fetch_with(
    local_bytes: impl FnOnce(&str) -> Option<Vec<u8>>,
    remote_bytes: impl FnOnce(&str) -> Option<Vec<u8>>,
    template: &str,
    url: &str,
    side: u32,
    offline_only: bool,
) -> Option<Decoded> {
    if let Some(bytes) = local_bytes(template)
        && let Some(decoded) = decode(&bytes, side)
    {
        return Some(decoded);
    }
    if offline_only {
        return None;
    }
    let bytes = remote_bytes(url)?;
    decode(&bytes, side)
}

fn decode(bytes: &[u8], side: u32) -> Option<Decoded> {
    let rgba =
        rune::image::raster_rgba_cover(bytes, side, rune::image::ImageLimits::default()).ok()?;
    let palette = dominant(&rgba);
    Some(Decoded {
        side,
        rgba,
        palette,
    })
}

/// Dominant colours: the mean colour (background) and the strongest hue bucket weighted by
/// chroma and brightness (accent).
pub fn dominant(rgba: &[u8]) -> Palette {
    const INV_255: f32 = 1.0 / 255.0;
    let pixels = rgba.as_chunks::<4>().0;
    // Cap sampled pixels at ~2,048 with an odd stride so large 600×600 covers stay sub-millisecond.
    let step = ((pixels.len() / 2048) | 1).max(7);
    let mut mean = [0u64; 3];
    let mut n = 0u64;
    let mut buckets = [[0f32; 4]; 12];
    for &[r, g, b, a] in pixels.iter().step_by(step) {
        if a < 128 {
            continue;
        }
        mean[0] += r as u64;
        mean[1] += g as u64;
        mean[2] += b as u64;
        n += 1;
        let (rf, gf, bf) = (r as f32 * INV_255, g as f32 * INV_255, b as f32 * INV_255);
        let max = rf.max(gf).max(bf);
        let min = rf.min(gf).min(bf);
        let chroma = max - min;
        if chroma < 0.12 || max < 0.18 {
            continue;
        }
        let hue = if max == rf {
            ((gf - bf) / chroma).rem_euclid(6.0)
        } else if max == gf {
            (bf - rf) / chroma + 2.0
        } else {
            (rf - gf) / chroma + 4.0
        } * 60.0;
        let w = chroma * chroma * max;
        let bin = &mut buckets[((hue / 30.0) as usize).min(11)];
        bin[0] += rf * w;
        bin[1] += gf * w;
        bin[2] += bf * w;
        bin[3] += w;
    }
    if n == 0 {
        return Palette::default();
    }
    let bg = mean.map(|c| (c / n) as u8);
    let best = buckets
        .iter()
        .max_by(|a, b| a[3].total_cmp(&b[3]))
        .copied()
        .unwrap_or_default();
    let accent = if best[3] > 0.0 {
        [0, 1, 2].map(|i| (best[i] / best[3] * 255.0) as u8)
    } else {
        bg
    };
    Palette::from_rgb(bg, accent)
}

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, VecDeque};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::Duration;

    use super::{ArtCache, CAP, Decoded, Entry, LARGE, SMALL, Slot, remember};
    use crate::theme::Palette;

    #[test]
    fn a_failed_fetch_is_not_retried_until_it_is_evicted() {
        let mut cache = ArtCache::default();
        assert!(cache.claim("https://example.test/miss/{w}x{h}.jpg", SMALL));
        assert!(!cache.claim("https://example.test/miss/{w}x{h}.jpg", SMALL));
        cache.finish("https://example.test/miss/{w}x{h}.jpg".into(), SMALL, None);
        assert!(
            !cache.claim("https://example.test/miss/{w}x{h}.jpg", SMALL),
            "a miss must not refetch on every claim"
        );
        for i in 0..CAP {
            let tpl = format!("https://example.test/{i}/{{w}}x{{h}}.jpg");
            assert!(cache.claim(&tpl, SMALL));
            cache.finish(tpl, SMALL, None);
        }
        assert!(
            cache.claim("https://example.test/miss/{w}x{h}.jpg", SMALL),
            "an evicted miss should be fetched again"
        );
    }

    #[test]
    fn finishing_the_same_url_twice_does_not_drop_it_early() {
        let mut map = HashMap::new();
        let mut order = VecDeque::new();
        let mut bytes = 0;
        let missing = || Entry {
            small: Slot::Missing,
            large: Slot::Empty,
        };
        remember(
            &mut order,
            &mut map,
            &mut bytes,
            "https://example.test/a.jpg".into(),
        );
        map.insert("https://example.test/a.jpg".into(), missing());
        remember(
            &mut order,
            &mut map,
            &mut bytes,
            "https://example.test/a.jpg".into(),
        );
        assert_eq!(
            order
                .iter()
                .filter(|url| url.as_str() == "https://example.test/a.jpg")
                .count(),
            1
        );
        for i in 0..CAP - 1 {
            let url = format!("https://example.test/{i}.jpg");
            map.insert(url.clone(), missing());
            remember(&mut order, &mut map, &mut bytes, url);
        }
        assert!(
            map.contains_key("https://example.test/a.jpg"),
            "the refreshed url should survive until it is actually the oldest"
        );
    }

    fn dummy(side: u32) -> Option<Decoded> {
        Some(Decoded {
            side,
            rgba: vec![255; (side * side * 4) as usize],
            palette: Palette::default(),
        })
    }

    #[test]
    fn byte_budget_evicts_oldest_large_covers_before_entry_cap() {
        let mut cache = ArtCache::default();
        // Each 600×600 cover is 1.44 MiB; 40 covers exceed the 48 MiB budget well below CAP=96.
        for i in 0..40 {
            let tpl = format!("https://example.test/large-{i}/{{w}}x{{h}}.jpg");
            assert!(cache.claim(&tpl, LARGE));
            cache.finish(tpl, LARGE, dummy(LARGE));
        }
        assert!(cache.bytes <= super::MAX_BYTES);
        assert!(
            !cache
                .map
                .contains_key("https://example.test/large-0/{w}x{h}.jpg")
        );
        assert!(
            cache
                .map
                .contains_key("https://example.test/large-39/{w}x{h}.jpg")
        );
    }

    #[test]
    fn late_thumbnail_does_not_repopulate_a_replaced_buffer() {
        let mut cache = ArtCache::default();
        assert!(cache.claim("cover", SMALL));
        assert!(cache.claim("cover", LARGE));
        cache.finish("cover".into(), LARGE, dummy(1));
        cache.finish("cover".into(), SMALL, dummy(1));
        assert!(matches!(cache.map["cover"].small, Slot::Empty));
        assert!(matches!(cache.map["cover"].large, Slot::Ready(_)));
    }

    #[test]
    fn large_upgrade_releases_small_buffer_and_serves_both_sizes() {
        let mut cache = ArtCache::default();
        let tpl = "https://example.test/cover/{w}x{h}.jpg";
        assert!(cache.claim(tpl, SMALL));
        cache.finish(tpl.into(), SMALL, dummy(4));
        assert!(matches!(cache.map[tpl].small, Slot::Ready(_)));

        assert!(cache.claim(tpl, LARGE));
        cache.finish(tpl.into(), LARGE, dummy(8));
        assert!(matches!(cache.map[tpl].large, Slot::Ready(_)));
        assert!(
            matches!(cache.map[tpl].small, Slot::Empty),
            "small buffer should be released once large is ready"
        );
        assert!(
            !cache.claim(tpl, SMALL),
            "ready large image satisfies subsequent small claims"
        );
    }

    fn test_png_1x1(rgb: [u8; 3]) -> Vec<u8> {
        use flate2::{Compression, Crc, write::ZlibEncoder};
        use std::io::Write;

        fn chunk(kind: &[u8; 4], data: &[u8], out: &mut Vec<u8>) {
            out.extend_from_slice(&(data.len() as u32).to_be_bytes());
            out.extend_from_slice(kind);
            out.extend_from_slice(data);
            let mut crc = Crc::new();
            crc.update(kind);
            crc.update(data);
            out.extend_from_slice(&crc.sum().to_be_bytes());
        }

        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        let mut ihdr = Vec::with_capacity(13);
        ihdr.extend_from_slice(&1u32.to_be_bytes());
        ihdr.extend_from_slice(&1u32.to_be_bytes());
        ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
        chunk(b"IHDR", &ihdr, &mut png);

        let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
        enc.write_all(&[0, rgb[0], rgb[1], rgb[2]]).unwrap();
        let idat = enc.finish().unwrap();
        chunk(b"IDAT", &idat, &mut png);
        chunk(b"IEND", &[], &mut png);
        png
    }

    #[test]
    fn local_download_artwork_takes_precedence_and_offline_mode_skips_http() {
        let local_png = test_png_1x1([220, 40, 60]);
        let remote_png = test_png_1x1([40, 120, 220]);
        let tpl = "https://example.test/cover/{w}x{h}.jpg";
        let url = "https://example.test/cover/360x360.jpg";

        // 1. Local download store artwork hits with zero remote HTTP call (even offline).
        let decoded = super::fetch_with(
            |t| {
                assert_eq!(t, tpl);
                Some(local_png.clone())
            },
            |_| panic!("must not fetch remotely when local download artwork exists"),
            tpl,
            url,
            16,
            true,
        )
        .expect("local PNG decodes");
        assert_eq!(decoded.side, 16);

        // 2. Missing local artwork in Offline Mode skips HTTP cleanly.
        let offline_miss = super::fetch_with(
            |_| None,
            |_| panic!("must not hit HTTP in offline mode"),
            tpl,
            url,
            16,
            true,
        );
        assert!(offline_miss.is_none());

        // 3. Missing local artwork while online falls back to remote HTTP.
        let remote_hit = super::fetch_with(
            |_| None,
            |u| {
                assert_eq!(u, url);
                Some(remote_png.clone())
            },
            tpl,
            url,
            16,
            false,
        )
        .expect("remote fallback decodes");
        assert_eq!(remote_hit.side, 16);

        // 4. Clearing missing slots lets offline misses retry once back online.
        let mut cache = ArtCache::default();
        assert!(cache.claim("miss", SMALL));
        cache.finish("miss".into(), SMALL, None);
        assert!(cache.claim("hit", SMALL));
        cache.finish("hit".into(), SMALL, dummy(4));
        assert!(!cache.claim("miss", SMALL));
        cache.clear_missing();
        assert!(cache.claim("miss", SMALL));
        assert!(!cache.claim("hit", SMALL));
    }

    // ── Local HTTP/1.1 keep-alive mock server & ArtLoader concurrency tests ──

    struct Gate {
        released: Mutex<bool>,
        cond: Condvar,
    }

    impl Gate {
        fn closed() -> Arc<Self> {
            Arc::new(Self {
                released: Mutex::new(false),
                cond: Condvar::new(),
            })
        }

        fn wait(&self) {
            let mut g = self.released.lock().unwrap();
            while !*g {
                g = self.cond.wait(g).unwrap();
            }
        }

        fn release(&self) {
            *self.released.lock().unwrap() = true;
            self.cond.notify_all();
        }
    }

    struct ServerState {
        png: Vec<u8>,
        active: AtomicUsize,
        peak_active: AtomicUsize,
        total_requests: AtomicUsize,
        tcp_connections: AtomicUsize,
        shutdown: AtomicBool,
        order: Mutex<Vec<String>>,
        active_cond: Condvar,
        active_lock: Mutex<usize>,
        delay: Duration,
        hero_delay: Duration,
        blocker_gate: Option<Arc<Gate>>,
    }

    struct MockArtServer {
        addr: std::net::SocketAddr,
        state: Arc<ServerState>,
        accept_thread: Option<std::thread::JoinHandle<()>>,
    }

    impl MockArtServer {
        fn start(delay: Duration, hero_delay: Duration, blocker_gate: Option<Arc<Gate>>) -> Self {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind loopback");
            let addr = listener.local_addr().unwrap();
            let state = Arc::new(ServerState {
                png: test_png_1x1([42, 160, 230]),
                active: AtomicUsize::new(0),
                peak_active: AtomicUsize::new(0),
                total_requests: AtomicUsize::new(0),
                tcp_connections: AtomicUsize::new(0),
                shutdown: AtomicBool::new(false),
                order: Mutex::new(Vec::new()),
                active_cond: Condvar::new(),
                active_lock: Mutex::new(0),
                delay,
                hero_delay,
                blocker_gate,
            });
            let accept_state = Arc::clone(&state);
            let accept_thread = std::thread::spawn(move || {
                let mut handlers = Vec::new();
                for stream in listener.incoming() {
                    if accept_state.shutdown.load(Ordering::Acquire) {
                        break;
                    }
                    let Ok(stream) = stream else {
                        break;
                    };
                    accept_state.tcp_connections.fetch_add(1, Ordering::Relaxed);
                    let conn_state = Arc::clone(&accept_state);
                    handlers.push(std::thread::spawn(move || {
                        serve_keep_alive(stream, conn_state);
                    }));
                }
                for h in handlers {
                    let _ = h.join();
                }
            });
            Self {
                addr,
                state,
                accept_thread: Some(accept_thread),
            }
        }

        fn url(&self, path: &str) -> String {
            format!("http://{}{path}", self.addr)
        }

        fn peak_concurrent(&self) -> usize {
            self.state.peak_active.load(Ordering::SeqCst)
        }

        fn total_requests(&self) -> usize {
            self.state.total_requests.load(Ordering::SeqCst)
        }

        fn tcp_connections(&self) -> usize {
            self.state.tcp_connections.load(Ordering::SeqCst)
        }

        fn request_order(&self) -> Vec<String> {
            self.state.order.lock().unwrap().clone()
        }

        fn wait_for_active(&self, target: usize, timeout: Duration) {
            let deadline = std::time::Instant::now() + timeout;
            let mut g = self.state.active_lock.lock().unwrap();
            while *g < target {
                let rem = deadline.saturating_duration_since(std::time::Instant::now());
                assert!(
                    !rem.is_zero(),
                    "timed out waiting for {target} active requests (saw {})",
                    *g
                );
                g = self.state.active_cond.wait_timeout(g, rem).unwrap().0;
            }
        }
    }

    impl Drop for MockArtServer {
        fn drop(&mut self) {
            self.state.shutdown.store(true, Ordering::Release);
            if let Some(gate) = &self.state.blocker_gate {
                gate.release();
            }
            // Wake the blocking `listener.accept()` call cleanly.
            let _ = std::net::TcpStream::connect(self.addr);
            if let Some(handle) = self.accept_thread.take() {
                let _ = handle.join();
            }
        }
    }

    fn read_http_request_path(
        stream: &mut std::net::TcpStream,
        shutdown: &AtomicBool,
    ) -> Option<String> {
        use std::io::Read;
        let mut buf = Vec::with_capacity(512);
        let mut chunk = [0u8; 512];
        loop {
            match stream.read(&mut chunk) {
                Ok(0) => return None,
                Ok(n) => {
                    buf.extend_from_slice(&chunk[..n]);
                    if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                    if buf.len() > 16 * 1024 {
                        return None;
                    }
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    if shutdown.load(Ordering::Acquire) {
                        return None;
                    }
                }
                Err(_) => return None,
            }
        }
        let head = std::str::from_utf8(&buf).ok()?;
        let line = head.lines().next()?;
        let path = line.split_whitespace().nth(1)?;
        Some(path.to_string())
    }

    fn serve_keep_alive(mut stream: std::net::TcpStream, state: Arc<ServerState>) {
        use std::io::Write;
        let _ = stream.set_read_timeout(Some(Duration::from_millis(100)));
        let _ = stream.set_nodelay(true);
        let response_header = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n",
            state.png.len()
        );
        while let Some(path) = read_http_request_path(&mut stream, &state.shutdown) {
            let cur = state.active.fetch_add(1, Ordering::SeqCst) + 1;
            state.peak_active.fetch_max(cur, Ordering::SeqCst);
            state.total_requests.fetch_add(1, Ordering::SeqCst);
            {
                let mut g = state.active_lock.lock().unwrap();
                *g += 1;
                state.active_cond.notify_all();
            }
            state.order.lock().unwrap().push(path.clone());

            if path.starts_with("/blocker")
                && let Some(gate) = &state.blocker_gate
            {
                gate.wait();
            } else if path.starts_with("/hero") && !state.hero_delay.is_zero() {
                std::thread::sleep(state.hero_delay);
            } else if !state.delay.is_zero() {
                std::thread::sleep(state.delay);
            }

            let write_ok = stream.write_all(response_header.as_bytes()).is_ok()
                && stream.write_all(&state.png).is_ok()
                && stream.flush().is_ok();

            state.active.fetch_sub(1, Ordering::SeqCst);
            {
                let mut g = state.active_lock.lock().unwrap();
                *g = g.saturating_sub(1);
                state.active_cond.notify_all();
            }
            if !write_ok {
                break;
            }
        }
    }

    fn loopback_test_loader(
        max_workers: usize,
        max_queued: usize,
        offline_mode: bool,
    ) -> super::ArtLoader {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .https_only(false)
            .proxy(None)
            .http_status_as_error(false)
            .max_redirects(0)
            .max_idle_connections(16)
            .max_idle_connections_per_host(max_workers)
            .max_idle_age(Duration::from_secs(30))
            .timeout_connect(Some(Duration::from_secs(5)))
            .timeout_recv_response(Some(Duration::from_secs(10)))
            .timeout_global(Some(Duration::from_secs(15)))
            .build()
            .into();
        super::ArtLoader::with_runner(
            max_workers,
            max_queued,
            Duration::from_secs(2),
            offline_mode,
            Arc::new(move |req, _be, offline| {
                super::fetch_with(
                    |_| None,
                    |remote| {
                        super::fetch_http_bytes(&agent, remote, |u| {
                            u.starts_with("http://127.0.0.1:")
                        })
                    },
                    &req.template,
                    &req.url,
                    req.px,
                    offline,
                )
            }),
        )
    }

    type DoneLog = (Mutex<Vec<(String, u32, bool)>>, Condvar);

    fn wait_until_count(
        done: &DoneLog,
        expected: usize,
        timeout: Duration,
    ) -> Vec<(String, u32, bool)> {
        let deadline = std::time::Instant::now() + timeout;
        let mut g = done.0.lock().unwrap();
        while g.len() < expected {
            let rem = deadline.saturating_duration_since(std::time::Instant::now());
            assert!(
                !rem.is_zero(),
                "timed out waiting for {expected} artwork completions (got {})",
                g.len()
            );
            g = done.1.wait_timeout(g, rem).unwrap().0;
        }
        g.clone()
    }

    #[test]
    fn bounded_pool_caps_concurrent_http_requests_and_reuses_connections_across_240_artworks() {
        let server = MockArtServer::start(Duration::from_millis(2), Duration::ZERO, None);
        let loader = loopback_test_loader(
            super::MAX_CONCURRENT_FETCHES,
            super::MAX_QUEUED_FETCHES,
            false,
        );
        let done = Arc::new((Mutex::new(Vec::new()), Condvar::new()));

        const COUNT: usize = 240;
        for i in 0..COUNT {
            let tpl = format!("cover-{i}");
            let url = server.url(&format!("/cover-{i}/360x360.png"));
            let done_cb = Arc::clone(&done);
            let outcome = loader.enqueue(
                super::ArtRequest {
                    template: tpl,
                    url,
                    px: 16,
                    check_downloads: false,
                    offline_mode: false,
                },
                None,
                move |template, side, decoded| {
                    let mut g = done_cb.0.lock().unwrap();
                    g.push((template, side, decoded.is_some()));
                    done_cb.1.notify_all();
                },
            );
            assert!(outcome.accepted);
            assert!(outcome.evicted.is_empty());
        }

        let results = wait_until_count(&done, COUNT, Duration::from_secs(15));
        assert_eq!(results.len(), COUNT);
        assert!(
            results.iter().all(|(_, _, ok)| *ok),
            "every queued artwork should decode cleanly"
        );
        assert_eq!(server.total_requests(), COUNT);
        let peak = server.peak_concurrent();
        assert!(
            peak <= super::MAX_CONCURRENT_FETCHES,
            "peak concurrent HTTP requests ({peak}) exceeded cap ({})",
            super::MAX_CONCURRENT_FETCHES
        );
        assert!(
            peak >= 2,
            "expected parallel worker execution, saw peak {peak}"
        );
        let conns = server.tcp_connections();
        assert!(
            conns <= super::MAX_CONCURRENT_FETCHES * 2,
            "shared ureq::Agent should reuse keep-alive TCP sockets across {COUNT} requests (opened {conns})"
        );
    }

    #[test]
    fn duplicate_urls_enqueued_simultaneously_are_deduplicated_to_single_http_fetch() {
        let gate = Gate::closed();
        let server = MockArtServer::start(Duration::ZERO, Duration::ZERO, Some(Arc::clone(&gate)));
        let loader = loopback_test_loader(1, 64, false);
        let done = Arc::new((Mutex::new(Vec::new()), Condvar::new()));

        // Enqueue one gated blocker so it stays in-flight on the sole worker.
        let done_cb = Arc::clone(&done);
        let first = loader.enqueue(
            super::ArtRequest {
                template: "inflight-dup".into(),
                url: server.url("/blocker-dup"),
                px: 16,
                check_downloads: false,
                offline_mode: false,
            },
            None,
            move |template, side, decoded| {
                let mut g = done_cb.0.lock().unwrap();
                g.push((template, side, decoded.is_some()));
                done_cb.1.notify_all();
            },
        );
        assert!(first.accepted);
        server.wait_for_active(1, Duration::from_secs(5));

        // 20 duplicates of the in-flight key must all be deduplicated.
        for _ in 0..20 {
            let dup = loader.enqueue(
                super::ArtRequest {
                    template: "inflight-dup".into(),
                    url: server.url("/blocker-dup"),
                    px: 16,
                    check_downloads: false,
                    offline_mode: false,
                },
                None,
                |_, _, _| panic!("deduplicated in-flight callback must not fire"),
            );
            assert!(!dup.accepted);
        }

        // Enqueue one queued key, then 20 duplicates of that queued key.
        let done_cb = Arc::clone(&done);
        let queued = loader.enqueue(
            super::ArtRequest {
                template: "queued-dup".into(),
                url: server.url("/queued-dup"),
                px: 16,
                check_downloads: false,
                offline_mode: false,
            },
            None,
            move |template, side, decoded| {
                let mut g = done_cb.0.lock().unwrap();
                g.push((template, side, decoded.is_some()));
                done_cb.1.notify_all();
            },
        );
        assert!(queued.accepted);
        for _ in 0..20 {
            let dup = loader.enqueue(
                super::ArtRequest {
                    template: "queued-dup".into(),
                    url: server.url("/queued-dup"),
                    px: 16,
                    check_downloads: false,
                    offline_mode: false,
                },
                None,
                |_, _, _| panic!("deduplicated queued callback must not fire"),
            );
            assert!(!dup.accepted);
        }

        gate.release();
        let results = wait_until_count(&done, 2, Duration::from_secs(5));
        assert_eq!(results.len(), 2);
        assert!(results.iter().all(|(_, _, ok)| *ok));
        assert_eq!(
            server.total_requests(),
            2,
            "duplicates must coalesce to a single HTTP fetch per unique key"
        );
    }

    #[test]
    fn high_priority_large_artwork_jumps_ahead_of_queued_small_thumbnails() {
        let gate = Gate::closed();
        let server = MockArtServer::start(
            Duration::ZERO,
            Duration::from_millis(20),
            Some(Arc::clone(&gate)),
        );
        let loader = loopback_test_loader(2, 64, false);
        let done = Arc::new((Mutex::new(Vec::new()), Condvar::new()));

        // Occupy both workers with gated blockers.
        for i in 0..2 {
            let done_cb = Arc::clone(&done);
            let out = loader.enqueue(
                super::ArtRequest {
                    template: format!("blocker-{i}"),
                    url: server.url(&format!("/blocker-{i}")),
                    px: SMALL,
                    check_downloads: false,
                    offline_mode: false,
                },
                None,
                move |template, side, decoded| {
                    let mut g = done_cb.0.lock().unwrap();
                    g.push((template, side, decoded.is_some()));
                    done_cb.1.notify_all();
                },
            );
            assert!(out.accepted);
        }
        server.wait_for_active(2, Duration::from_secs(5));

        // Queue 30 SMALL thumbnails first.
        for i in 0..30 {
            let done_cb = Arc::clone(&done);
            let out = loader.enqueue(
                super::ArtRequest {
                    template: format!("small-{i}"),
                    url: server.url(&format!("/small-{i}")),
                    px: SMALL,
                    check_downloads: false,
                    offline_mode: false,
                },
                None,
                move |template, side, decoded| {
                    let mut g = done_cb.0.lock().unwrap();
                    g.push((template, side, decoded.is_some()));
                    done_cb.1.notify_all();
                },
            );
            assert!(out.accepted);
        }

        // Enqueue 2 LARGE hero covers AFTER all 30 SMALL thumbnails.
        for i in 0..2 {
            let done_cb = Arc::clone(&done);
            let out = loader.enqueue(
                super::ArtRequest {
                    template: format!("hero-{i}"),
                    url: server.url(&format!("/hero-{i}")),
                    px: LARGE,
                    check_downloads: false,
                    offline_mode: false,
                },
                None,
                move |template, side, decoded| {
                    let mut g = done_cb.0.lock().unwrap();
                    g.push((template, side, decoded.is_some()));
                    done_cb.1.notify_all();
                },
            );
            assert!(out.accepted);
        }

        gate.release();
        let results = wait_until_count(&done, 34, Duration::from_secs(15));
        assert_eq!(results.len(), 34);
        assert!(results.iter().all(|(_, _, ok)| *ok));

        let order = server.request_order();
        assert_eq!(order.len(), 34);
        assert!(order[0].starts_with("/blocker-"));
        assert!(order[1].starts_with("/blocker-"));
        assert!(
            order[2].starts_with("/hero-") && order[3].starts_with("/hero-"),
            "LARGE artwork must jump ahead of all queued SMALL thumbnails; got {:?}",
            &order[..6]
        );
    }

    #[test]
    fn offline_mode_suppresses_http_in_loader_and_live_toggle_blocks_queued_requests() {
        // 1. Offline from the start: zero HTTP requests even when 20 artworks are enqueued.
        let server = MockArtServer::start(Duration::ZERO, Duration::ZERO, None);
        let loader = loopback_test_loader(4, 64, true);
        let done = Arc::new((Mutex::new(Vec::new()), Condvar::new()));

        for i in 0..20 {
            let done_cb = Arc::clone(&done);
            let out = loader.enqueue(
                super::ArtRequest {
                    template: format!("offline-{i}"),
                    url: server.url(&format!("/offline-{i}")),
                    px: 16,
                    check_downloads: false,
                    offline_mode: true,
                },
                None,
                move |template, side, decoded| {
                    let mut g = done_cb.0.lock().unwrap();
                    g.push((template, side, decoded.is_some()));
                    done_cb.1.notify_all();
                },
            );
            assert!(out.accepted);
        }
        let results = wait_until_count(&done, 20, Duration::from_secs(5));
        assert!(results.iter().all(|(_, _, ok)| !*ok));
        assert_eq!(server.total_requests(), 0);

        // 2. Live Offline Mode toggle suppresses already-queued remote requests before they fire.
        let gate = Gate::closed();
        let live_server =
            MockArtServer::start(Duration::ZERO, Duration::ZERO, Some(Arc::clone(&gate)));
        let live_loader = loopback_test_loader(1, 64, false);
        let live_done = Arc::new((Mutex::new(Vec::new()), Condvar::new()));

        let done_cb = Arc::clone(&live_done);
        live_loader.enqueue(
            super::ArtRequest {
                template: "pre-offline".into(),
                url: live_server.url("/blocker-pre"),
                px: 16,
                check_downloads: false,
                offline_mode: false,
            },
            None,
            move |template, side, decoded| {
                let mut g = done_cb.0.lock().unwrap();
                g.push((template, side, decoded.is_some()));
                done_cb.1.notify_all();
            },
        );
        live_server.wait_for_active(1, Duration::from_secs(5));

        for i in 0..10 {
            let done_cb = Arc::clone(&live_done);
            live_loader.enqueue(
                super::ArtRequest {
                    template: format!("queued-before-offline-{i}"),
                    url: live_server.url(&format!("/queued-{i}")),
                    px: 16,
                    check_downloads: false,
                    offline_mode: false,
                },
                None,
                move |template, side, decoded| {
                    let mut g = done_cb.0.lock().unwrap();
                    g.push((template, side, decoded.is_some()));
                    done_cb.1.notify_all();
                },
            );
        }

        live_loader.set_offline_mode(true);
        gate.release();

        let live_results = wait_until_count(&live_done, 11, Duration::from_secs(5));
        assert_eq!(live_results.len(), 11);
        assert_eq!(
            live_server.total_requests(),
            1,
            "only the already-in-flight pre-toggle request should have hit HTTP"
        );
    }

    #[test]
    fn queue_eviction_upgrade_and_navigation_cancellation_release_loading_slots() {
        let gate = Gate::closed();
        let server = MockArtServer::start(Duration::ZERO, Duration::ZERO, Some(Arc::clone(&gate)));
        let loader = loopback_test_loader(1, 4, false);
        let mut cache = ArtCache::default();
        let done = Arc::new((Mutex::new(Vec::new()), Condvar::new()));

        // Occupy the single worker so queued items stay pending while we inspect eviction/cancel.
        assert!(cache.claim("blocker", 16));
        let done_cb = Arc::clone(&done);
        loader.enqueue(
            super::ArtRequest {
                template: "blocker".into(),
                url: server.url("/blocker-evict"),
                px: 16,
                check_downloads: false,
                offline_mode: false,
            },
            None,
            move |template, side, decoded| {
                let mut g = done_cb.0.lock().unwrap();
                g.push((template, side, decoded.is_some()));
                done_cb.1.notify_all();
            },
        );
        server.wait_for_active(1, Duration::from_secs(5));

        // Enqueue 6 SMALL items into a queue capped at 4 -> oldest 2 ("s-0", "s-1") must evict.
        let mut evicted_all = Vec::new();
        for i in 0..6 {
            let tpl = format!("s-{i}");
            assert!(cache.claim(&tpl, 16));
            let done_cb = Arc::clone(&done);
            let out = loader.enqueue(
                super::ArtRequest {
                    template: tpl.clone(),
                    url: server.url(&format!("/s-{i}")),
                    px: 16,
                    check_downloads: false,
                    offline_mode: false,
                },
                None,
                move |template, side, decoded| {
                    let mut g = done_cb.0.lock().unwrap();
                    g.push((template, side, decoded.is_some()));
                    done_cb.1.notify_all();
                },
            );
            assert!(out.accepted);
            for (ev_tpl, ev_px) in out.evicted {
                cache.cancel(&ev_tpl, ev_px);
                evicted_all.push(ev_tpl);
            }
        }
        assert_eq!(evicted_all, ["s-0", "s-1"]);
        // Cancelled/evicted entries must be re-claimable instead of stuck in Slot::Loading.
        assert!(cache.claim("s-0", 16));
        cache.cancel("s-0", 16);

        // Upgrading a queued SMALL ("s-5") to LARGE drops the redundant SMALL job cleanly.
        assert!(cache.claim("s-5", LARGE));
        let done_cb = Arc::clone(&done);
        let upgrade = loader.enqueue(
            super::ArtRequest {
                template: "s-5".into(),
                url: server.url("/s-5-large"),
                px: LARGE,
                check_downloads: false,
                offline_mode: false,
            },
            None,
            move |template, side, decoded| {
                let mut g = done_cb.0.lock().unwrap();
                g.push((template, side, decoded.is_some()));
                done_cb.1.notify_all();
            },
        );
        assert!(upgrade.accepted);
        assert_eq!(upgrade.evicted, vec![("s-5".to_string(), 16)]);
        for (ev_tpl, ev_px) in upgrade.evicted {
            cache.cancel(&ev_tpl, ev_px);
        }

        // Navigating away drops stale SMALL items ("s-2", "s-3") while keeping persistent ("s-4")
        // and high-priority LARGE ("s-5").
        let cancelled = loader.cancel_normal_except(|tpl| tpl == "s-4");
        let cancelled_names: Vec<_> = cancelled.iter().map(|(t, _)| t.as_str()).collect();
        assert_eq!(cancelled_names, ["s-2", "s-3"]);
        for (tpl, px) in cancelled {
            cache.cancel(&tpl, px);
        }
        assert!(cache.claim("s-2", 16));

        gate.release();
        // Remaining completions: blocker + s-5 (LARGE) + s-4 (kept SMALL) = 3.
        let results = wait_until_count(&done, 3, Duration::from_secs(5));
        assert_eq!(results.len(), 3);
        assert_eq!(server.total_requests(), 3);
        let order = server.request_order();
        assert_eq!(order, ["/blocker-evict", "/s-5-large", "/s-4"]);
    }

    #[test]
    fn safe_https_url_and_redirect_resolution() {
        assert!(super::is_safe_https_url(
            "https://is1-ssl.mzstatic.com/image/thumb/Music/360x360bb.jpg"
        ));
        assert!(!super::is_safe_https_url(
            "http://is1-ssl.mzstatic.com/image/thumb/Music/360x360bb.jpg"
        ));
        assert!(!super::is_safe_https_url(
            "https://user:pass@is1-ssl.mzstatic.com/a.jpg"
        ));
        assert!(!super::is_safe_https_url(
            "https://is1-ssl.mzstatic.com/a\nb.jpg"
        ));
        assert_eq!(
            super::resolve_redirect("https://cdn.example.test/a/b.jpg", "/c/d.jpg").as_deref(),
            Some("https://cdn.example.test/c/d.jpg")
        );
        assert_eq!(
            super::resolve_redirect("https://cdn.example.test/a/b.jpg", "next.jpg").as_deref(),
            Some("https://cdn.example.test/a/next.jpg")
        );
        assert_eq!(
            super::resolve_redirect(
                "https://cdn.example.test/a/b.jpg",
                "//other.example.test/x.jpg"
            )
            .as_deref(),
            Some("https://other.example.test/x.jpg")
        );
    }
}
