//! Interactive full-terminal browser and player (`lyra-cli tui`).
//!
//! Architecture:
//! - [`TuiBackend`] abstracts standalone (`MockCatalog`+`MockPlayback` or `AppleMusic`+`NativePlayback`)
//!   and remote (`RemoteClient` + `Catalog`) execution.
//! - [`TuiApp`] is a pure state machine whose key handling and frame rendering are completely
//!   decoupled from TTY I/O so they can be verified headlessly in unit tests.
//! - Nothing on the UI thread waits for the network: [`Loader`] fetches lists on their own
//!   threads and [`PlayerWorker`] runs the playback backend on another.

use std::fmt::Write as _;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, mpsc};
use std::time::Duration;

use lyra_core::{
    Album, Catalog, Playback, PlaybackPref, PlayerState, Playlist, SearchResults, StreamQuality,
    Track,
};
use lyra_mpris::{ControlStatus, QualitySnapshot, QueueEntry, RepeatMode};

use crate::cli::{SeekTarget, VolumeTarget};
use crate::creds::AudioDefaults;
use crate::format::{
    format_duration_ms, format_progress_bar, pad_column, sanitize_terminal, state_icon,
    truncate_text,
};
use crate::remote::{RemoteClient, RemoteControl};
use crate::standalone::{fetch_favorites, format_core_err};
use crate::term::{Key, KeyReader, TerminalGuard, terminal_size, termination_signal, write_frame};

fn unavailable_track_message(title: &str) -> String {
    let clean = sanitize_terminal(title);
    if clean.trim().is_empty() {
        "Selected track is unavailable".to_string()
    } else {
        format!("Track \"{clean}\" is unavailable")
    }
}

/// Filters `tracks` to playable items while validating that `tracks[start_index]` itself is
/// playable (never silently falling back to index 0 when the user selected an unavailable track).
fn filter_playable_selection(
    tracks: Vec<Track>,
    start_index: usize,
) -> Result<(Vec<Track>, usize), String> {
    let Some(chosen) = tracks.get(start_index) else {
        return Err("no track selected".to_string());
    };
    if !chosen.playable() {
        return Err(unavailable_track_message(&chosen.title));
    }
    let mut playable = Vec::with_capacity(tracks.len());
    let mut mapped_start = 0usize;
    for (i, track) in tracks.into_iter().enumerate() {
        if track.playable() {
            if i == start_index {
                mapped_start = playable.len();
            }
            playable.push(track);
        }
    }
    if playable.is_empty() {
        return Err("no playable tracks in selection".to_string());
    }
    Ok((playable, mapped_start))
}

/// Active main panel in the TUI.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TuiTab {
    Songs,
    Albums,
    Playlists,
    Favorites,
    Queue,
    Search,
}

/// Optional drilled-down collection view stacked on top of a tab.
#[derive(Clone, Debug, PartialEq)]
pub enum DetailView {
    Album {
        id: String,
        title: String,
        artist: String,
        tracks: Vec<Track>,
        return_to: TuiTab,
    },
    Playlist {
        id: String,
        title: String,
        curator: String,
        tracks: Vec<Track>,
        return_to: TuiTab,
    },
}

/// Flattened selectable entry inside the Search tab.
#[derive(Clone, Debug, PartialEq)]
pub enum SearchRow {
    Track(Track),
    Album(Album),
    Playlist(Playlist),
}

/// Backend operations driving [`TuiApp`].
pub trait TuiBackend {
    fn mode_label(&self) -> &'static str;
    fn status(&mut self) -> Result<ControlStatus, String>;
    fn queue(&mut self) -> Result<Vec<QueueEntry>, String>;
    /// Where [`Loader`] fetches lists from.
    fn catalog(&self) -> Arc<dyn Catalog>;
    fn play_tracks(&mut self, tracks: Vec<Track>, start_index: usize) -> Result<(), String>;
    /// Adds songs to the end of the queue. A Lyra window has no command for this, so in remote
    /// mode its queue keeps the songs it was started with.
    fn append_tracks(&mut self, _tracks: Vec<Track>) {}
    fn play_queue_index(&mut self, index: usize) -> Result<(), String>;
    fn toggle_play(&mut self) -> Result<(), String>;
    fn next(&mut self) -> Result<(), String>;
    fn prev(&mut self) -> Result<(), String>;
    fn seek_relative_ms(&mut self, delta_ms: i64) -> Result<(), String>;
    fn adjust_volume(&mut self, delta_pct: i16) -> Result<(), String>;
    fn playback_error(&self) -> Option<&str> {
        None
    }
    /// Asks for a fresh status and queue soon.
    fn refresh(&mut self) {}
    fn tick(&mut self) {}
    fn shutdown(&mut self) {}
}

// ── Standalone TUI Backend ───────────────────────────────────────────────────

/// In-process TUI backend backed by [`Catalog`] + [`Playback`] (`--mock` or real standalone).
pub struct StandaloneTuiBackend {
    catalog: Arc<dyn Catalog>,
    playback: Arc<dyn Playback>,
    queue: Vec<Track>,
    current: Option<usize>,
    volume_pct: u8,
    pref: PlaybackPref,
    quality: Option<StreamQuality>,
    mode_label: &'static str,
    auto_advance_blocked: bool,
    last_transition_seq: Option<u64>,
    last_error: Option<String>,
}

impl StandaloneTuiBackend {
    pub fn new(
        catalog: Arc<dyn Catalog>,
        playback: Arc<dyn Playback>,
        defaults: AudioDefaults,
        mock: bool,
    ) -> Self {
        let _ = playback.set_volume(defaults.volume_pct);
        Self {
            catalog,
            playback,
            queue: Vec::new(),
            current: None,
            volume_pct: defaults.volume_pct,
            pref: defaults.pref,
            quality: None,
            mode_label: if mock { "MOCK" } else { "STANDALONE" },
            auto_advance_blocked: false,
            last_transition_seq: None,
            last_error: None,
        }
    }

    fn prefetch_from(&self, idx: usize) {
        if idx + 1 >= self.queue.len() || self.queue[idx + 1].id == self.queue[idx].id {
            let _ = self.playback.prefetch(&[], self.pref);
            return;
        }
        let end = self.queue.len().min(idx + 3);
        let mut slice_end = idx + 1;
        while slice_end < end {
            if slice_end > idx + 1 && self.queue[slice_end].id == self.queue[slice_end - 1].id {
                break;
            }
            slice_end += 1;
        }
        let _ = self
            .playback
            .prefetch(&self.queue[idx + 1..slice_end], self.pref);
    }

    fn sync_seamless_transition(&mut self, st: &lyra_core::PlayerStatus) {
        if !matches!(st.state, PlayerState::Playing | PlayerState::Paused) {
            return;
        }
        let Some(cur) = self.current else {
            return;
        };
        let seq_advanced = match self.last_transition_seq {
            None => {
                self.last_transition_seq = Some(st.transition_seq);
                false
            }
            Some(prev) => st.transition_seq > prev,
        };
        let Some(next) = self.queue.get(cur + 1) else {
            return;
        };
        let id_moved_to_next =
            st.track_id.as_deref() == Some(next.id.as_str()) && self.queue[cur].id != next.id;
        if id_moved_to_next || (seq_advanced && st.track_id.as_deref() == Some(next.id.as_str())) {
            let next_idx = cur + 1;
            self.current = Some(next_idx);
            self.last_transition_seq = Some(st.transition_seq);
            self.auto_advance_blocked = false;
            self.prefetch_from(next_idx);
        }
    }

    fn start_index(&mut self, idx: usize) -> Result<(), String> {
        let Some(track) = self.queue.get(idx).cloned() else {
            return Err("queue index out of range".to_string());
        };
        let _ = self.playback.set_volume(self.volume_pct);
        let q = match self.playback.play(&track, self.pref, 0) {
            Ok(q) => q,
            Err(err) => {
                let msg = format_core_err(err);
                self.last_error = Some(msg.clone());
                return Err(msg);
            }
        };
        self.current = Some(idx);
        self.quality = Some(q);
        self.auto_advance_blocked = false;
        self.last_transition_seq = None;
        self.last_error = None;
        self.prefetch_from(idx);
        Ok(())
    }
}

impl TuiBackend for StandaloneTuiBackend {
    fn mode_label(&self) -> &'static str {
        self.mode_label
    }

    fn status(&mut self) -> Result<ControlStatus, String> {
        let st = match self.playback.status() {
            Ok(st) => st,
            Err(err) => {
                let msg = format_core_err(err);
                self.last_error = Some(msg.clone());
                return Err(msg);
            }
        };
        if let Some(live_q) = &st.quality {
            self.quality = Some(live_q.clone());
        }
        self.sync_seamless_transition(&st);
        let track = self.current.and_then(|i| self.queue.get(i));
        let state = match st.state {
            PlayerState::Playing => {
                self.last_error = None;
                "Playing"
            }
            PlayerState::Paused => {
                self.last_error = None;
                "Paused"
            }
            PlayerState::Loading if track.is_some() => "Loading",
            PlayerState::Error => {
                if self.last_error.is_none() {
                    let what = track
                        .map(|t| format!("Playback failed for \"{}\"", sanitize_terminal(&t.title)))
                        .unwrap_or_else(|| "Playback error".to_string());
                    self.last_error = Some(what);
                }
                "Error"
            }
            _ if self.last_error.is_some() => "Error",
            _ => "Stopped",
        };
        let duration_ms = if !st.duration.is_zero() {
            st.duration.as_millis() as u64
        } else {
            track.map_or(0, |t| t.duration_ms)
        };
        let can_next = self.current.is_some_and(|i| i + 1 < self.queue.len());
        let can_prev = self.current.is_some_and(|i| i > 0);
        Ok(ControlStatus {
            state: state.to_string(),
            track_id: track.map(|t| t.id.clone()),
            title: track.map(|t| t.title.clone()),
            artist: track.map(|t| t.artist.clone()),
            album: track.map(|t| t.album.clone()),
            position_ms: st.position.as_millis() as u64,
            duration_ms,
            volume: f64::from(self.volume_pct) / 100.0,
            shuffle: false,
            repeat: RepeatMode::Off,
            quality: self.quality.as_ref().map(QualitySnapshot::from),
            can_next,
            can_prev,
        })
    }

    fn queue(&mut self) -> Result<Vec<QueueEntry>, String> {
        let Some(cur) = self.current else {
            return Ok(Vec::new());
        };
        Ok(self.queue[cur..]
            .iter()
            .enumerate()
            .map(|(offset, track)| QueueEntry::from_track(track, offset == 0))
            .collect())
    }

    fn catalog(&self) -> Arc<dyn Catalog> {
        Arc::clone(&self.catalog)
    }

    fn play_tracks(&mut self, tracks: Vec<Track>, start_index: usize) -> Result<(), String> {
        let (playable, mapped_start) = filter_playable_selection(tracks, start_index)?;
        self.queue = playable;
        self.auto_advance_blocked = false;
        self.start_index(mapped_start)
    }

    fn append_tracks(&mut self, tracks: Vec<Track>) {
        let had = self.queue.len();
        self.queue
            .extend(tracks.into_iter().filter(Track::playable));
        // The player prepares the next two songs, which may only have arrived now.
        if let Some(cur) = self.current
            && self.queue.len() > had
            && had < cur + 3
        {
            self.prefetch_from(cur);
        }
    }

    fn play_queue_index(&mut self, index: usize) -> Result<(), String> {
        let cur = self.current.unwrap_or(0);
        let abs = cur.saturating_add(index);
        if abs >= self.queue.len() {
            return Ok(());
        }
        self.auto_advance_blocked = false;
        self.start_index(abs)
    }

    fn toggle_play(&mut self) -> Result<(), String> {
        let st = self.playback.status().map_err(format_core_err)?;
        match st.state {
            PlayerState::Playing | PlayerState::Loading => {
                self.playback.pause().map_err(format_core_err)
            }
            PlayerState::Paused => self.playback.resume().map_err(format_core_err),
            _ => {
                self.auto_advance_blocked = false;
                if let Some(idx) = self.current {
                    self.start_index(idx)
                } else {
                    Ok(())
                }
            }
        }
    }

    fn next(&mut self) -> Result<(), String> {
        let Some(cur) = self.current else {
            return Ok(());
        };
        self.auto_advance_blocked = false;
        if cur + 1 < self.queue.len() {
            self.start_index(cur + 1)
        } else {
            Ok(())
        }
    }

    fn prev(&mut self) -> Result<(), String> {
        let Some(cur) = self.current else {
            return Ok(());
        };
        self.auto_advance_blocked = false;
        let pos_ms = self
            .playback
            .status()
            .map(|s| s.position.as_millis() as u64)
            .unwrap_or(0);
        if pos_ms > 3_500 || cur == 0 {
            self.playback.seek(0).map_err(format_core_err)
        } else {
            self.start_index(cur - 1)
        }
    }

    fn seek_relative_ms(&mut self, delta_ms: i64) -> Result<(), String> {
        let st = self.playback.status().map_err(format_core_err)?;
        let cur = st.position.as_millis() as i64;
        let max_dur = if st.duration.is_zero() {
            self.current
                .and_then(|i| self.queue.get(i))
                .map_or(i64::MAX, |t| t.duration_ms as i64)
        } else {
            st.duration.as_millis() as i64
        };
        let target = cur.saturating_add(delta_ms).clamp(0, max_dur) as u64;
        self.playback.seek(target).map_err(format_core_err)
    }

    fn adjust_volume(&mut self, delta_pct: i16) -> Result<(), String> {
        let next = (i16::from(self.volume_pct) + delta_pct).clamp(0, 100) as u8;
        self.volume_pct = next;
        self.playback.set_volume(next).map_err(format_core_err)
    }

    fn playback_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    fn tick(&mut self) {
        let Ok(st) = self.playback.status() else {
            return;
        };
        self.sync_seamless_transition(&st);
        if !self.auto_advance_blocked
            && st.state == PlayerState::Ended
            && let Some(cur) = self.current
            && cur + 1 < self.queue.len()
            && let Err(err) = self.start_index(cur + 1)
        {
            self.auto_advance_blocked = true;
            self.last_error = Some(format!("Auto-advance failed: {err}"));
        }
    }

    fn shutdown(&mut self) {
        let _ = self.playback.stop();
    }
}

// ── Remote TUI Backend ───────────────────────────────────────────────────────

/// TUI backend controlling a running Lyra GUI over D-Bus while browsing the catalog directly
/// (never touches FairPlay `session.lock`).
pub struct RemoteTuiBackend<R = RemoteClient> {
    remote: R,
    catalog: Arc<dyn Catalog>,
}

impl<R> RemoteTuiBackend<R> {
    pub fn new(remote: R, catalog: Arc<dyn Catalog>) -> Self {
        Self { remote, catalog }
    }
}

impl<R: RemoteControl> TuiBackend for RemoteTuiBackend<R> {
    fn mode_label(&self) -> &'static str {
        "REMOTE"
    }

    fn status(&mut self) -> Result<ControlStatus, String> {
        self.remote.status()
    }

    fn queue(&mut self) -> Result<Vec<QueueEntry>, String> {
        self.remote.queue()
    }

    fn catalog(&self) -> Arc<dyn Catalog> {
        Arc::clone(&self.catalog)
    }

    fn play_tracks(&mut self, tracks: Vec<Track>, start_index: usize) -> Result<(), String> {
        let (playable, mapped_start) = filter_playable_selection(tracks, start_index)?;
        let ids: Vec<String> = playable.into_iter().map(|t| t.id).collect();
        self.remote.play_tracks(&ids, mapped_start)
    }

    fn play_queue_index(&mut self, index: usize) -> Result<(), String> {
        let entries = self.remote.queue()?;
        if index >= entries.len() {
            return Ok(());
        }
        let ids: Vec<String> = entries.into_iter().map(|e| e.id).collect();
        self.remote.play_tracks(&ids, index)
    }

    fn toggle_play(&mut self) -> Result<(), String> {
        self.remote.toggle()
    }

    fn next(&mut self) -> Result<(), String> {
        self.remote.next()
    }

    fn prev(&mut self) -> Result<(), String> {
        self.remote.prev()
    }

    fn seek_relative_ms(&mut self, delta_ms: i64) -> Result<(), String> {
        self.remote.seek(SeekTarget::RelativeMs(delta_ms))
    }

    fn adjust_volume(&mut self, delta_pct: i16) -> Result<(), String> {
        self.remote.set_volume(VolumeTarget::Delta(delta_pct))?;
        Ok(())
    }
}

// ── Playback Worker ──────────────────────────────────────────────────────────

enum PlayerCmd {
    PlayTracks(Vec<Track>, usize),
    AppendTracks(Vec<Track>),
    PlayQueueIndex(usize),
    Toggle,
    Next,
    Prev,
    SeekBy(i64),
    VolumeBy(i16),
    /// Only publish a fresh snapshot.
    Refresh,
    Quit,
}

struct PlayerSnapshot {
    status: Result<ControlStatus, String>,
    queue: Result<Vec<QueueEntry>, String>,
    error: Option<String>,
}

struct PlayerShared {
    snapshot: Mutex<PlayerSnapshot>,
    /// Bumped with every snapshot, so the UI knows when to read it.
    revision: AtomicU64,
    /// The Queue tab is open. The queue can be long, so it is only copied when shown.
    queue_wanted: AtomicBool,
}

impl PlayerShared {
    fn snapshot(&self) -> MutexGuard<'_, PlayerSnapshot> {
        self.snapshot.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn publish(&self, backend: &mut dyn TuiBackend, command_error: Option<String>) {
        let status = backend.status();
        let queue = self
            .queue_wanted
            .swap(false, Ordering::AcqRel)
            .then(|| backend.queue());
        let error = command_error.or_else(|| backend.playback_error().map(str::to_string));
        let mut snapshot = self.snapshot();
        snapshot.status = status;
        snapshot.error = error;
        if let Some(queue) = queue {
            snapshot.queue = queue;
        }
        drop(snapshot);
        self.revision.fetch_add(1, Ordering::AcqRel);
    }

    /// Shows `song` as loading, or the current one when the next song is not known yet.
    fn publish_loading(&self, song: Option<QueueEntry>) {
        let mut snapshot = self.snapshot();
        snapshot.error = None;
        if let Ok(status) = &mut snapshot.status {
            status.state = "Loading".to_string();
            if let Some(song) = song {
                status.track_id = Some(song.id);
                status.title = Some(song.title);
                status.artist = Some(song.artist);
                status.album = Some(song.album);
                status.duration_ms = song.duration_ms;
                status.position_ms = 0;
                status.quality = None;
            }
        }
        drop(snapshot);
        self.revision.fetch_add(1, Ordering::AcqRel);
    }
}

/// How often the worker reads the player's position and moves on to the next song.
const PLAYER_TICK: Duration = Duration::from_millis(250);
/// How long quitting waits for the player to stop. Starting a song can take longer.
const PLAYER_QUIT: Duration = Duration::from_secs(1);

/// Runs a playback backend on its own thread: starting a song waits for Apple's servers, and
/// the interface stays usable meanwhile. Commands return at once; their result shows up in the
/// next snapshot.
struct PlayerWorker {
    mode_label: &'static str,
    catalog: Arc<dyn Catalog>,
    commands: mpsc::Sender<PlayerCmd>,
    stopped: mpsc::Receiver<()>,
    shared: Arc<PlayerShared>,
    error: Option<String>,
}

impl PlayerWorker {
    fn spawn(mut backend: Box<dyn TuiBackend + Send>) -> std::io::Result<Self> {
        let (commands, inbox) = mpsc::channel();
        let (stopped_tx, stopped) = mpsc::channel();
        let shared = Arc::new(PlayerShared {
            snapshot: Mutex::new(PlayerSnapshot {
                status: Ok(TuiApp::idle_status()),
                queue: Ok(Vec::new()),
                error: None,
            }),
            revision: AtomicU64::new(0),
            queue_wanted: AtomicBool::new(false),
        });
        let worker = Self {
            mode_label: backend.mode_label(),
            catalog: backend.catalog(),
            commands,
            stopped,
            shared: Arc::clone(&shared),
            error: None,
        };
        std::thread::Builder::new()
            .name("lyra-cli-player".into())
            .spawn(move || {
                Self::run(backend.as_mut(), &inbox, &shared);
                backend.shutdown();
                let _ = stopped_tx.send(());
            })?;
        Ok(worker)
    }

    fn run(backend: &mut dyn TuiBackend, inbox: &mpsc::Receiver<PlayerCmd>, shared: &PlayerShared) {
        // A failed command stays on screen until another one runs.
        let mut command_error = None;
        shared.publish(backend, None);
        loop {
            let command = inbox.recv_timeout(PLAYER_TICK);
            // These can wait for the network before the backend reports anything.
            match &command {
                Ok(PlayerCmd::PlayTracks(tracks, start)) => shared
                    .publish_loading(tracks.get(*start).map(|t| QueueEntry::from_track(t, true))),
                Ok(PlayerCmd::PlayQueueIndex(index)) => {
                    let song = match &shared.snapshot().queue {
                        Ok(queue) => queue.get(*index).cloned(),
                        Err(_) => None,
                    };
                    shared.publish_loading(song);
                }
                Ok(PlayerCmd::Next | PlayerCmd::Prev) => shared.publish_loading(None),
                _ => {}
            }
            let result = match command {
                Ok(PlayerCmd::PlayTracks(tracks, start)) => backend.play_tracks(tracks, start),
                Ok(PlayerCmd::PlayQueueIndex(index)) => backend.play_queue_index(index),
                Ok(PlayerCmd::Toggle) => backend.toggle_play(),
                Ok(PlayerCmd::Next) => backend.next(),
                Ok(PlayerCmd::Prev) => backend.prev(),
                Ok(PlayerCmd::SeekBy(ms)) => backend.seek_relative_ms(ms),
                Ok(PlayerCmd::VolumeBy(pct)) => backend.adjust_volume(pct),
                Ok(PlayerCmd::AppendTracks(tracks)) => {
                    backend.append_tracks(tracks);
                    shared.publish(backend, command_error.clone());
                    continue;
                }
                Ok(PlayerCmd::Refresh) => {
                    shared.publish(backend, command_error.clone());
                    continue;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    backend.tick();
                    shared.publish(backend, command_error.clone());
                    continue;
                }
                Ok(PlayerCmd::Quit) | Err(mpsc::RecvTimeoutError::Disconnected) => return,
            };
            command_error = result.err();
            shared.publish(backend, command_error.clone());
        }
    }

    fn revision(&self) -> u64 {
        self.shared.revision.load(Ordering::Acquire)
    }

    fn send(&self, command: PlayerCmd) -> Result<(), String> {
        self.commands
            .send(command)
            .map_err(|_| "the player stopped; restart lyra-cli".to_string())
    }
}

impl TuiBackend for PlayerWorker {
    fn mode_label(&self) -> &'static str {
        self.mode_label
    }

    fn catalog(&self) -> Arc<dyn Catalog> {
        Arc::clone(&self.catalog)
    }

    fn status(&mut self) -> Result<ControlStatus, String> {
        let snapshot = self.shared.snapshot();
        self.error.clone_from(&snapshot.error);
        snapshot.status.clone()
    }

    fn queue(&mut self) -> Result<Vec<QueueEntry>, String> {
        self.shared.queue_wanted.store(true, Ordering::Release);
        self.shared.snapshot().queue.clone()
    }

    fn refresh(&mut self) {
        let _ = self.send(PlayerCmd::Refresh);
    }

    fn play_tracks(&mut self, tracks: Vec<Track>, start_index: usize) -> Result<(), String> {
        self.send(PlayerCmd::PlayTracks(tracks, start_index))
    }

    fn append_tracks(&mut self, tracks: Vec<Track>) {
        let _ = self.send(PlayerCmd::AppendTracks(tracks));
    }

    fn play_queue_index(&mut self, index: usize) -> Result<(), String> {
        self.send(PlayerCmd::PlayQueueIndex(index))
    }

    fn toggle_play(&mut self) -> Result<(), String> {
        self.send(PlayerCmd::Toggle)
    }

    fn next(&mut self) -> Result<(), String> {
        self.send(PlayerCmd::Next)
    }

    fn prev(&mut self) -> Result<(), String> {
        self.send(PlayerCmd::Prev)
    }

    fn seek_relative_ms(&mut self, delta_ms: i64) -> Result<(), String> {
        self.send(PlayerCmd::SeekBy(delta_ms))
    }

    fn adjust_volume(&mut self, delta_pct: i16) -> Result<(), String> {
        self.send(PlayerCmd::VolumeBy(delta_pct))
    }

    fn playback_error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    fn shutdown(&mut self) {
        if self.send(PlayerCmd::Quit).is_ok() {
            let _ = self.stopped.recv_timeout(PLAYER_QUIT);
        }
    }
}

// ── Catalog Loader ───────────────────────────────────────────────────────────

/// What a list is loaded for. Each has at most one load running.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Slot {
    Songs,
    Albums,
    Playlists,
    Favorites,
    Search,
    Detail,
}

const SLOTS: usize = 6;

/// A finished load, or one page of the songs.
enum Loaded {
    Songs(Vec<Track>),
    /// No more song pages follow.
    SongsEnd(Result<(), String>),
    Albums(Result<Vec<Album>, String>),
    Playlists(Result<Vec<Playlist>, String>),
    Favorites(Result<Vec<Track>, String>),
    Search(String, Result<SearchResults, String>),
    Album(TuiTab, Result<Album, String>),
    Playlist(TuiTab, Result<Playlist, String>),
}

struct LoadMsg {
    slot: Slot,
    ticket: u64,
    loaded: Loaded,
}

/// Fetches lists on background threads. A slot's newer load replaces the older one, whose
/// answer is then dropped.
struct Loader {
    tx: mpsc::Sender<LoadMsg>,
    rx: mpsc::Receiver<LoadMsg>,
    /// The ticket each slot waits for.
    waiting: [Option<u64>; SLOTS],
    tickets: u64,
}

impl Loader {
    fn new() -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            tx,
            rx,
            waiting: [None; SLOTS],
            tickets: 0,
        }
    }

    fn is_loading(&self, slot: Slot) -> bool {
        self.waiting[slot as usize].is_some()
    }

    fn cancel(&mut self, slot: Slot) {
        self.waiting[slot as usize] = None;
    }

    /// Runs `fetch` on its own thread. It hands over results through the callback, which
    /// returns `false` once nobody reads them.
    fn start(
        &mut self,
        slot: Slot,
        catalog: Arc<dyn Catalog>,
        fetch: impl FnOnce(&dyn Catalog, &mut dyn FnMut(Loaded) -> bool) + Send + 'static,
    ) -> Result<(), String> {
        self.tickets += 1;
        let ticket = self.tickets;
        let tx = self.tx.clone();
        std::thread::Builder::new()
            .name("lyra-cli-load".into())
            .spawn(move || {
                fetch(catalog.as_ref(), &mut |loaded| {
                    tx.send(LoadMsg {
                        slot,
                        ticket,
                        loaded,
                    })
                    .is_ok()
                });
            })
            .map_err(|e| format!("cannot start loading: {e}"))?;
        self.waiting[slot as usize] = Some(ticket);
        Ok(())
    }

    /// The next result somebody still waits for.
    fn take(&mut self) -> Option<Loaded> {
        loop {
            let msg = self.rx.try_recv().ok()?;
            if let Some(loaded) = self.accept(msg) {
                return Some(loaded);
            }
        }
    }

    fn accept(&mut self, msg: LoadMsg) -> Option<Loaded> {
        let waiting = &mut self.waiting[msg.slot as usize];
        if *waiting != Some(msg.ticket) {
            return None;
        }
        if !matches!(msg.loaded, Loaded::Songs(_)) {
            *waiting = None;
        }
        Some(msg.loaded)
    }
}

// ── TUI State Machine ────────────────────────────────────────────────────────

/// Headless-testable state machine for the interactive terminal UI.
pub struct TuiApp {
    pub mode_label: &'static str,
    pub tab: TuiTab,
    pub detail: Option<DetailView>,
    pub selected: usize,
    pub scroll: usize,
    pub search_editing: bool,
    pub search_query: String,
    pub search_rows: Vec<SearchRow>,
    pub search_error: Option<String>,
    pub songs: Option<Vec<Track>>,
    pub albums: Option<Vec<Album>>,
    pub playlists: Option<Vec<Playlist>>,
    pub favorites: Option<Vec<Track>>,
    pub queue: Vec<QueueEntry>,
    pub now_playing: ControlStatus,
    pub playback_error: Option<String>,
    pub notice: Option<String>,
    pub should_quit: bool,
    loader: Loader,
    /// The songs being loaded replace the list on screen, which stays until the first page.
    songs_reloading: bool,
    /// The queue was started from the songs while they were loading, so the rest joins it.
    songs_join_queue: bool,
}

impl TuiApp {
    fn idle_status() -> ControlStatus {
        ControlStatus {
            state: "Stopped".to_string(),
            volume: 0.8,
            ..ControlStatus::default()
        }
    }

    pub fn new(mode_label: &'static str) -> Self {
        Self {
            mode_label,
            tab: TuiTab::Songs,
            detail: None,
            selected: 0,
            scroll: 0,
            search_editing: false,
            search_query: String::new(),
            search_rows: Vec::new(),
            search_error: None,
            songs: None,
            albums: None,
            playlists: None,
            favorites: None,
            queue: Vec::new(),
            now_playing: Self::idle_status(),
            playback_error: None,
            notice: None,
            should_quit: false,
            loader: Loader::new(),
            songs_reloading: false,
            songs_join_queue: false,
        }
    }

    /// Reads the initial status and starts loading the default tab.
    pub fn init(&mut self, backend: &mut dyn TuiBackend) {
        self.refresh_status(backend);
        self.ensure_tab_loaded(backend, false);
    }

    pub fn refresh_status(&mut self, backend: &mut dyn TuiBackend) {
        match backend.status() {
            Ok(st) => {
                self.now_playing = st;
                if let Some(err) = backend.playback_error() {
                    self.playback_error = Some(err.to_string());
                } else if self.now_playing.state == "Error" {
                    if self.playback_error.is_none() {
                        self.playback_error = Some("Playback error".to_string());
                    }
                } else if matches!(self.now_playing.state.as_str(), "Playing" | "Paused") {
                    self.playback_error = None;
                }
            }
            Err(e) => {
                self.now_playing.state = "Error".to_string();
                self.playback_error = Some(e.clone());
                self.notice = Some(e);
            }
        }
        if self.tab == TuiTab::Queue
            && self.detail.is_none()
            && let Ok(q) = backend.queue()
        {
            self.queue = q;
            self.clamp_selection();
        }
    }

    pub fn current_len(&self) -> usize {
        if let Some(detail) = &self.detail {
            return match detail {
                DetailView::Album { tracks, .. } | DetailView::Playlist { tracks, .. } => {
                    tracks.len()
                }
            };
        }
        match self.tab {
            TuiTab::Songs => self.songs.as_ref().map_or(0, Vec::len),
            TuiTab::Albums => self.albums.as_ref().map_or(0, Vec::len),
            TuiTab::Playlists => self.playlists.as_ref().map_or(0, Vec::len),
            TuiTab::Favorites => self.favorites.as_ref().map_or(0, Vec::len),
            TuiTab::Queue => self.queue.len(),
            TuiTab::Search => self.search_rows.len(),
        }
    }

    fn clamp_selection(&mut self) {
        let len = self.current_len();
        if len == 0 {
            self.selected = 0;
            self.scroll = 0;
        } else if self.selected >= len {
            self.selected = len - 1;
        }
    }

    fn switch_tab(&mut self, tab: TuiTab, backend: &mut dyn TuiBackend) {
        self.tab = tab;
        self.detail = None;
        self.selected = 0;
        self.scroll = 0;
        self.search_editing = false;
        self.notice = None;
        self.loader.cancel(Slot::Detail);
        self.ensure_tab_loaded(backend, tab == TuiTab::Queue);
    }

    fn ensure_tab_loaded(&mut self, backend: &mut dyn TuiBackend, force: bool) {
        match self.tab {
            TuiTab::Songs if force || self.songs.is_none() => {
                if !self.loader.is_loading(Slot::Songs) {
                    self.songs_reloading = true;
                    self.load(Slot::Songs, backend, |catalog, send| {
                        let end = catalog
                            .library_songs_paged(&mut |page| send(Loaded::Songs(page)))
                            .map_err(format_core_err);
                        send(Loaded::SongsEnd(end));
                    });
                }
            }
            TuiTab::Albums if force || self.albums.is_none() => {
                if !self.loader.is_loading(Slot::Albums) {
                    self.load(Slot::Albums, backend, |catalog, send| {
                        send(Loaded::Albums(
                            catalog.library_albums().map_err(format_core_err),
                        ));
                    });
                }
            }
            TuiTab::Playlists if force || self.playlists.is_none() => {
                if !self.loader.is_loading(Slot::Playlists) {
                    self.load(Slot::Playlists, backend, |catalog, send| {
                        send(Loaded::Playlists(
                            catalog.library_playlists().map_err(format_core_err),
                        ));
                    });
                }
            }
            TuiTab::Favorites if force || self.favorites.is_none() => {
                if !self.loader.is_loading(Slot::Favorites) {
                    self.load(Slot::Favorites, backend, |catalog, send| {
                        send(Loaded::Favorites(fetch_favorites(catalog)));
                    });
                }
            }
            TuiTab::Queue => {
                match backend.queue() {
                    Ok(list) => self.queue = list,
                    Err(e) => self.notice = Some(e),
                }
                backend.refresh();
            }
            TuiTab::Search if force => self.run_search(backend),
            _ => {}
        }
        self.clamp_selection();
    }

    fn load(
        &mut self,
        slot: Slot,
        backend: &dyn TuiBackend,
        fetch: impl FnOnce(&dyn Catalog, &mut dyn FnMut(Loaded) -> bool) + Send + 'static,
    ) {
        if let Err(e) = self.loader.start(slot, backend.catalog(), fetch) {
            self.notice = Some(e);
        }
    }

    /// Shows what finished loading. Returns whether anything changed.
    pub fn poll_loads(&mut self, backend: &mut dyn TuiBackend) -> bool {
        let mut changed = false;
        while let Some(loaded) = self.loader.take() {
            self.apply(loaded, backend);
            changed = true;
        }
        changed
    }

    fn apply(&mut self, loaded: Loaded, backend: &mut dyn TuiBackend) {
        /// A failed load keeps the list from before, if there was one.
        fn settle<T>(
            list: &mut Option<Vec<T>>,
            result: Result<Vec<T>, String>,
            notice: &mut Option<String>,
        ) {
            match result {
                Ok(items) => *list = Some(items),
                Err(e) => {
                    list.get_or_insert_default();
                    *notice = Some(e);
                }
            }
        }
        match loaded {
            Loaded::Songs(page) => {
                if std::mem::take(&mut self.songs_reloading) {
                    self.songs = None;
                }
                if self.songs_join_queue {
                    backend.append_tracks(page.clone());
                }
                self.songs.get_or_insert_default().extend(page);
            }
            Loaded::SongsEnd(result) => {
                self.songs_join_queue = false;
                if std::mem::take(&mut self.songs_reloading) && result.is_ok() {
                    self.songs = None;
                }
                self.songs.get_or_insert_default();
                if let Err(e) = result {
                    self.notice = Some(e);
                }
            }
            Loaded::Albums(result) => settle(&mut self.albums, result, &mut self.notice),
            Loaded::Playlists(result) => settle(&mut self.playlists, result, &mut self.notice),
            Loaded::Favorites(result) => settle(&mut self.favorites, result, &mut self.notice),
            Loaded::Search(query, result) => self.show_results(&query, result),
            Loaded::Album(return_to, result) => {
                self.show_detail(result.map(|album| DetailView::Album {
                    id: album.id,
                    title: album.title,
                    artist: album.artist,
                    tracks: album.tracks,
                    return_to,
                }));
            }
            Loaded::Playlist(return_to, result) => {
                self.show_detail(result.map(|pl| DetailView::Playlist {
                    id: pl.id,
                    title: pl.title,
                    curator: pl.curator,
                    tracks: pl.tracks,
                    return_to,
                }));
            }
        }
        self.clamp_selection();
    }

    fn show_detail(&mut self, detail: Result<DetailView, String>) {
        match detail {
            Ok(detail) => {
                self.detail = Some(detail);
                self.selected = 0;
                self.scroll = 0;
                self.notice = None;
            }
            Err(e) => self.notice = Some(e),
        }
    }

    /// Whether the list on screen is still loading.
    fn is_loading(&self) -> bool {
        self.detail.is_none()
            && match self.tab {
                TuiTab::Songs => self.loader.is_loading(Slot::Songs),
                TuiTab::Albums => self.loader.is_loading(Slot::Albums),
                TuiTab::Playlists => self.loader.is_loading(Slot::Playlists),
                TuiTab::Favorites => self.loader.is_loading(Slot::Favorites),
                TuiTab::Search => self.loader.is_loading(Slot::Search),
                TuiTab::Queue => false,
            }
    }

    fn run_search(&mut self, backend: &mut dyn TuiBackend) {
        self.search_rows.clear();
        self.search_error = None;
        self.notice = None;
        self.selected = 0;
        self.scroll = 0;
        let query = self.search_query.trim().to_string();
        if query.is_empty() {
            self.loader.cancel(Slot::Search);
            return;
        }
        self.load(Slot::Search, backend, |catalog, send| {
            let result = catalog.search(&query).map_err(format_core_err);
            send(Loaded::Search(query, result));
        });
    }

    fn show_results(&mut self, query: &str, result: Result<SearchResults, String>) {
        match result {
            Ok(res) => {
                let songs = res.songs.into_iter().take(20).map(SearchRow::Track);
                let albums = res.albums.into_iter().take(10).map(SearchRow::Album);
                let playlists = res.playlists.into_iter().take(10).map(SearchRow::Playlist);
                self.search_rows = songs.chain(albums).chain(playlists).collect();
                if self.search_rows.is_empty() && self.tab == TuiTab::Search {
                    self.notice = Some(format!("No results for \"{query}\""));
                }
            }
            Err(e) => self.search_error = Some(e),
        }
    }

    /// Processes a single key event against the state machine and backend.
    pub fn handle_key(&mut self, key: Key, backend: &mut dyn TuiBackend) {
        if key == Key::CtrlC {
            self.should_quit = true;
            return;
        }

        if self.search_editing {
            match key {
                Key::Esc => {
                    self.search_editing = false;
                }
                Key::Enter => {
                    self.search_editing = false;
                    self.run_search(backend);
                }
                Key::Backspace => {
                    self.search_query.pop();
                    self.search_error = None;
                }
                Key::Char(c) => {
                    self.search_query.push(c);
                    self.search_error = None;
                }
                _ => {}
            }
            return;
        }

        match key {
            Key::Char('q') => self.should_quit = true,
            Key::Char('/') => {
                self.tab = TuiTab::Search;
                self.detail = None;
                self.search_editing = true;
                self.notice = None;
                self.loader.cancel(Slot::Detail);
            }
            Key::Char('1') => self.switch_tab(TuiTab::Songs, backend),
            Key::Char('2') => self.switch_tab(TuiTab::Albums, backend),
            Key::Char('3') => self.switch_tab(TuiTab::Playlists, backend),
            Key::Char('4') => self.switch_tab(TuiTab::Favorites, backend),
            Key::Char('5') => self.switch_tab(TuiTab::Queue, backend),
            Key::Char('r') => {
                self.notice = None;
                self.ensure_tab_loaded(backend, true);
                self.refresh_status(backend);
            }
            Key::Char('j') | Key::Down => self.move_selection(1),
            Key::Char('k') | Key::Up => self.move_selection(-1),
            Key::PageDown => self.move_selection(10),
            Key::PageUp => self.move_selection(-10),
            Key::Char('g') | Key::Home => {
                self.selected = 0;
                self.scroll = 0;
            }
            Key::Char('G') | Key::End => {
                let len = self.current_len();
                if len > 0 {
                    self.selected = len - 1;
                }
            }
            Key::Esc | Key::Backspace | Key::Char('h') => {
                if self.loader.is_loading(Slot::Detail) {
                    self.loader.cancel(Slot::Detail);
                    self.notice = None;
                } else if let Some(detail) = self.detail.take() {
                    self.tab = match detail {
                        DetailView::Album { return_to, .. }
                        | DetailView::Playlist { return_to, .. } => return_to,
                    };
                    self.selected = 0;
                    self.scroll = 0;
                    self.notice = None;
                }
            }
            Key::Enter => self.activate_selected(backend),
            Key::Char(' ') => {
                if let Err(e) = backend.toggle_play() {
                    self.playback_error = Some(e.clone());
                    self.notice = Some(e);
                } else {
                    self.playback_error = None;
                    self.notice = None;
                }
                self.refresh_status(backend);
            }
            Key::Char('n') => {
                if let Err(e) = backend.next() {
                    self.playback_error = Some(e.clone());
                    self.notice = Some(e);
                } else {
                    self.playback_error = None;
                    self.notice = None;
                }
                self.refresh_status(backend);
            }
            Key::Char('p') => {
                if let Err(e) = backend.prev() {
                    self.playback_error = Some(e.clone());
                    self.notice = Some(e);
                } else {
                    self.playback_error = None;
                    self.notice = None;
                }
                self.refresh_status(backend);
            }
            Key::Left => {
                if let Err(e) = backend.seek_relative_ms(-10_000) {
                    self.playback_error = Some(e.clone());
                    self.notice = Some(e);
                } else {
                    self.notice = None;
                }
                self.refresh_status(backend);
            }
            Key::Right => {
                if let Err(e) = backend.seek_relative_ms(10_000) {
                    self.playback_error = Some(e.clone());
                    self.notice = Some(e);
                } else {
                    self.notice = None;
                }
                self.refresh_status(backend);
            }
            Key::Char('+') | Key::Char('=') => {
                if let Err(e) = backend.adjust_volume(5) {
                    self.playback_error = Some(e.clone());
                    self.notice = Some(e);
                } else {
                    self.notice = None;
                }
                self.refresh_status(backend);
            }
            Key::Char('-') => {
                if let Err(e) = backend.adjust_volume(-5) {
                    self.playback_error = Some(e.clone());
                    self.notice = Some(e);
                } else {
                    self.notice = None;
                }
                self.refresh_status(backend);
            }
            _ => {}
        }
    }

    fn move_selection(&mut self, delta: isize) {
        let len = self.current_len();
        if len == 0 {
            self.selected = 0;
            return;
        }
        let next = (self.selected as isize + delta).clamp(0, len as isize - 1) as usize;
        self.selected = next;
    }

    fn play_selected_tracks(
        &mut self,
        tracks: Vec<Track>,
        start_index: usize,
        backend: &mut dyn TuiBackend,
    ) {
        let Some(chosen) = tracks.get(start_index) else {
            return;
        };
        if !chosen.playable() {
            self.notice = Some(unavailable_track_message(&chosen.title));
            return;
        }
        // While a reload still shows the old list, the pages to come repeat it.
        self.songs_join_queue = self.tab == TuiTab::Songs
            && self.detail.is_none()
            && self.loader.is_loading(Slot::Songs)
            && !self.songs_reloading;
        match backend.play_tracks(tracks, start_index) {
            Ok(()) => {
                self.notice = None;
                self.playback_error = None;
            }
            Err(e) => {
                self.notice = Some(e.clone());
                self.playback_error = Some(e);
            }
        }
        self.refresh_status(backend);
    }

    fn activate_selected(&mut self, backend: &mut dyn TuiBackend) {
        if let Some(detail) = &self.detail {
            let tracks = match detail {
                DetailView::Album { tracks, .. } | DetailView::Playlist { tracks, .. } => {
                    tracks.clone()
                }
            };
            if !tracks.is_empty() {
                self.play_selected_tracks(tracks, self.selected, backend);
            }
            return;
        }

        match self.tab {
            TuiTab::Songs => {
                if let Some(tracks) = self.songs.clone()
                    && !tracks.is_empty()
                {
                    self.play_selected_tracks(tracks, self.selected, backend);
                }
            }
            TuiTab::Favorites => {
                if let Some(tracks) = self.favorites.clone()
                    && !tracks.is_empty()
                {
                    self.play_selected_tracks(tracks, self.selected, backend);
                }
            }
            TuiTab::Albums => {
                let album = self.albums.as_ref().and_then(|l| l.get(self.selected));
                if let Some((id, title)) = album.map(|a| (a.id.clone(), a.title.clone())) {
                    self.open_album(id, &title, TuiTab::Albums, backend);
                }
            }
            TuiTab::Playlists => {
                let playlist = self.playlists.as_ref().and_then(|l| l.get(self.selected));
                if let Some((id, title)) = playlist.map(|p| (p.id.clone(), p.title.clone())) {
                    self.open_playlist(id, &title, TuiTab::Playlists, backend);
                }
            }
            TuiTab::Queue => {
                if self.selected < self.queue.len() {
                    if let Err(e) = backend.play_queue_index(self.selected) {
                        self.playback_error = Some(e.clone());
                        self.notice = Some(e);
                    } else {
                        self.playback_error = None;
                        self.notice = None;
                    }
                    self.refresh_status(backend);
                }
            }
            TuiTab::Search => {
                let row = self.search_rows.get(self.selected).cloned();
                match row {
                    Some(SearchRow::Track(_)) => {
                        let tracks: Vec<Track> = self
                            .search_rows
                            .iter()
                            .filter_map(|r| match r {
                                SearchRow::Track(t) => Some(t.clone()),
                                _ => None,
                            })
                            .collect();
                        let track_idx = self.search_rows[..=self.selected]
                            .iter()
                            .filter(|r| matches!(r, SearchRow::Track(_)))
                            .count()
                            .saturating_sub(1);
                        self.play_selected_tracks(tracks, track_idx, backend);
                    }
                    Some(SearchRow::Album(album)) => {
                        self.open_album(album.id, &album.title, TuiTab::Search, backend);
                    }
                    Some(SearchRow::Playlist(pl)) => {
                        self.open_playlist(pl.id, &pl.title, TuiTab::Search, backend);
                    }
                    None => {}
                }
            }
        }
    }

    fn open_album(
        &mut self,
        id: String,
        title: &str,
        return_to: TuiTab,
        backend: &mut dyn TuiBackend,
    ) {
        self.notice = Some(format!("Opening {title}…"));
        self.load(Slot::Detail, backend, move |catalog, send| {
            let album = catalog.album(&id).map_err(format_core_err);
            send(Loaded::Album(return_to, album));
        });
    }

    fn open_playlist(
        &mut self,
        id: String,
        title: &str,
        return_to: TuiTab,
        backend: &mut dyn TuiBackend,
    ) {
        self.notice = Some(format!("Opening {title}…"));
        self.load(Slot::Detail, backend, move |catalog, send| {
            let playlist = catalog.playlist(&id).map_err(format_core_err);
            send(Loaded::Playlist(return_to, playlist));
        });
    }

    /// Renders a complete ANSI terminal frame sized to `width x height`.
    pub fn render_frame(&mut self, width: usize, height: usize) -> String {
        let w = width.max(40);
        let h = height.max(10);

        // Layout:
        //   row 0: title + tabs
        //   row 1: subheader / search input / detail breadcrumb
        //   row 2: separator
        //   rows 3..(h-4): scrollable list body
        //   row h-4: separator
        //   row h-3: now playing title/artist + quality + volume
        //   row h-2: progress bar + time
        //   row h-1: keybinding help bar
        let list_rows = h.saturating_sub(7).max(1);
        self.adjust_scroll(list_rows);

        let mut out = String::with_capacity(w * h + 512);
        out.push_str("\x1b[H");

        // ── Row 0: Title & Tab bar ───────────────────────────────────────────
        let tabs = [
            (TuiTab::Songs, "[1] Songs"),
            (TuiTab::Albums, "[2] Albums"),
            (TuiTab::Playlists, "[3] Playlists"),
            (TuiTab::Favorites, "[4] Favorites"),
            (TuiTab::Queue, "[5] Queue"),
            (TuiTab::Search, "[/] Search"),
        ];
        let mut header_plain = format!(" LYRA ({})  ", self.mode_label);
        out.push_str("\x1b[2K\x1b[1;36m");
        out.push_str(&header_plain);
        out.push_str("\x1b[0m");
        for (tab, label) in tabs {
            let active = self.detail.is_none() && self.tab == tab;
            if header_plain.chars().count() + label.chars().count() + 1 > w {
                break;
            }
            if active {
                let _ = write!(out, "\x1b[7;1m {label} \x1b[0m ");
                header_plain.push_str(&format!(" {label}  "));
            } else {
                let _ = write!(out, "\x1b[2m{label}\x1b[0m  ");
                header_plain.push_str(&format!("{label}  "));
            }
        }
        out.push('\n');

        // ── Row 1: Subheader / Search bar / Notice ───────────────────────────
        let (subheader, sub_color) = if let Some(detail) = &self.detail {
            if let Some(msg) = &self.notice {
                (format!(" {}", sanitize_terminal(msg)), "\x1b[33m")
            } else {
                let text = match detail {
                    DetailView::Album {
                        id, title, artist, ..
                    } => format!(
                        " Album: {} — {} [{}]  (Esc/Backspace to go back)",
                        sanitize_terminal(title),
                        sanitize_terminal(artist),
                        sanitize_terminal(id)
                    ),
                    DetailView::Playlist {
                        id, title, curator, ..
                    } => {
                        let title = sanitize_terminal(title);
                        let curator = sanitize_terminal(curator);
                        let id = sanitize_terminal(id);
                        if curator.is_empty() {
                            format!(" Playlist: {title} [{id}]  (Esc/Backspace to go back)")
                        } else {
                            format!(
                                " Playlist: {title} — {curator} [{id}]  (Esc/Backspace to go back)"
                            )
                        }
                    }
                };
                (text, "\x1b[1m")
            }
        } else if self.tab == TuiTab::Search {
            let query = sanitize_terminal(&self.search_query);
            if self.search_editing {
                (
                    format!(" Search: {query}_  [Enter] Search  [Esc] Done"),
                    "\x1b[1;32m",
                )
            } else if let Some(msg) = &self.notice {
                (
                    format!(" Search: {query}  —  {}", sanitize_terminal(msg)),
                    "\x1b[33m",
                )
            } else {
                (format!(" Search: {query}  [/] Edit query"), "\x1b[1m")
            }
        } else if let Some(msg) = &self.notice {
            (format!(" {}", sanitize_terminal(msg)), "\x1b[33m")
        } else {
            let count = self.current_len();
            let title = match self.tab {
                TuiTab::Songs => "Library Songs",
                TuiTab::Albums => "Library Albums",
                TuiTab::Playlists => "Library Playlists",
                TuiTab::Favorites => "Favorite Songs",
                TuiTab::Queue => "Up Next Queue",
                TuiTab::Search => "Search",
            };
            let text = match (self.is_loading(), count) {
                (false, _) => format!(" {title} ({count})"),
                (true, 0) => format!(" {title}"),
                (true, _) => format!(" {title} ({count}, loading more…)"),
            };
            (text, "\x1b[1m")
        };
        let _ = writeln!(
            out,
            "\x1b[2K{sub_color}{}\x1b[0m",
            truncate_text(&subheader, w)
        );

        // ── Row 2: Top divider ───────────────────────────────────────────────
        let divider: String = "─".repeat(w);
        let _ = writeln!(out, "\x1b[2K\x1b[2m{divider}\x1b[0m");

        // ── Body rows ────────────────────────────────────────────────────────
        let lines = self.body_rows(w);
        if lines.is_empty() {
            let (empty_msg, empty_color) = if self.tab == TuiTab::Search
                && self.detail.is_none()
                && let Some(err) = &self.search_error
            {
                (
                    format!("  Search error: {}", sanitize_terminal(err)),
                    "\x1b[33m",
                )
            } else {
                let text = match self.tab {
                    TuiTab::Search if self.is_loading() => "  Searching…",
                    _ if self.is_loading() => "  Loading…",
                    TuiTab::Search if self.search_query.trim().is_empty() => {
                        "  Press '/' to search Apple Music catalog."
                    }
                    TuiTab::Search => "  No matching results.",
                    TuiTab::Queue => "  Queue is empty. Select a song and press Enter to play.",
                    TuiTab::Favorites => "  No favorite songs found.",
                    _ => "  No items to display.",
                };
                (text.to_string(), "\x1b[2m")
            };
            let _ = writeln!(
                out,
                "\x1b[2K{empty_color}{}\x1b[0m",
                truncate_text(&empty_msg, w)
            );
            for _ in 1..list_rows {
                out.push_str("\x1b[2K\n");
            }
        } else {
            let end = (self.scroll + list_rows).min(lines.len());
            for (idx, line) in lines.iter().enumerate().take(end).skip(self.scroll) {
                let padded = pad_column(line, w);
                if idx == self.selected {
                    let _ = writeln!(out, "\x1b[2K\x1b[7m{padded}\x1b[0m");
                } else {
                    let _ = writeln!(out, "\x1b[2K{padded}");
                }
            }
            for _ in (end - self.scroll)..list_rows {
                out.push_str("\x1b[2K\n");
            }
        }

        // ── Bottom divider ───────────────────────────────────────────────────
        let _ = writeln!(out, "\x1b[2K\x1b[2m{divider}\x1b[0m");

        // ── Now Playing Bar (2 lines) ────────────────────────────────────────
        let np = &self.now_playing;
        let state = sanitize_terminal(&np.state);
        let icon = state_icon(&state);
        let vol_pct = (np.volume.clamp(0.0, 1.0) * 100.0).round() as u8;
        let quality_badge = np
            .quality
            .as_ref()
            .map(|q| sanitize_terminal(&q.label))
            .filter(|label| !label.is_empty())
            .map(|label| format!("[{label}]  "))
            .unwrap_or_default();
        let right_meta = format!("{quality_badge}Vol {vol_pct}% ");
        let left_max = w.saturating_sub(right_meta.chars().count() + 1);
        let is_error = self.playback_error.is_some() || state == "Error";
        let left_np = if let Some(err) = &self.playback_error {
            format!(" ! Playback error: {}", sanitize_terminal(err))
        } else if state == "Error" {
            match np.title.as_deref().filter(|s| !s.is_empty()) {
                Some(title) => {
                    let title = sanitize_terminal(title);
                    let artist = sanitize_terminal(np.artist.as_deref().unwrap_or(""));
                    if artist.is_empty() {
                        format!(" ! Playback error — {title}")
                    } else {
                        format!(" ! Playback error — {title} — {artist}")
                    }
                }
                None => " ! Playback error".to_string(),
            }
        } else {
            match np.title.as_deref().filter(|s| !s.is_empty()) {
                Some(title) => {
                    let title = sanitize_terminal(title);
                    let artist = sanitize_terminal(np.artist.as_deref().unwrap_or(""));
                    let album = sanitize_terminal(np.album.as_deref().unwrap_or(""));
                    if album.is_empty() {
                        format!(" {icon} {title} — {artist}")
                    } else {
                        format!(" {icon} {title} — {artist} · {album}")
                    }
                }
                None => format!(" {icon} Stopped — Nothing playing"),
            }
        };
        let left_color = if is_error { "\x1b[1;31m" } else { "\x1b[1m" };
        let left_padded = pad_column(&left_np, left_max);
        let _ = writeln!(
            out,
            "\x1b[2K{left_color}{left_padded}\x1b[0m \x1b[32m{right_meta}\x1b[0m"
        );

        let time_label = format!(
            " {} / {} ",
            format_duration_ms(np.position_ms),
            format_duration_ms(np.duration_ms)
        );
        let bar_w = w.saturating_sub(time_label.chars().count() + 4).max(8);
        let bar = format_progress_bar(np.position_ms, np.duration_ms, bar_w);
        let _ = writeln!(out, "\x1b[2K  {bar}{time_label}");

        // ── Keybinding Help Bar ──────────────────────────────────────────────
        let help = " [j/k] Move [Enter] Open [Space] Pause [n/p] Skip [←/→] Seek [+/-] Vol [/] Search [q] Quit";
        let _ = write!(out, "\x1b[2K\x1b[2m{}\x1b[0m", truncate_text(help, w));

        out
    }

    fn adjust_scroll(&mut self, viewport: usize) {
        let len = self.current_len();
        if len == 0 {
            self.selected = 0;
            self.scroll = 0;
            return;
        }
        if self.selected >= len {
            self.selected = len - 1;
        }
        if self.selected < self.scroll {
            self.scroll = self.selected;
        } else if self.selected >= self.scroll + viewport {
            self.scroll = self.selected + 1 - viewport;
        }
    }

    fn body_rows(&self, width: usize) -> Vec<String> {
        let active_id = self.now_playing.track_id.as_deref();
        if let Some(detail) = &self.detail {
            let tracks = match detail {
                DetailView::Album { tracks, .. } | DetailView::Playlist { tracks, .. } => tracks,
            };
            return format_track_rows(tracks, active_id, width);
        }

        match self.tab {
            TuiTab::Songs => self
                .songs
                .as_deref()
                .map(|t| format_track_rows(t, active_id, width))
                .unwrap_or_default(),
            TuiTab::Favorites => self
                .favorites
                .as_deref()
                .map(|t| format_track_rows(t, active_id, width))
                .unwrap_or_default(),
            TuiTab::Albums => self
                .albums
                .as_deref()
                .map(|albums| {
                    albums
                        .iter()
                        .enumerate()
                        .map(|(i, a)| {
                            let year = a
                                .release_year
                                .map(|y| y.to_string())
                                .unwrap_or_else(|| "    ".to_string());
                            let title_w = width.saturating_sub(36).max(16);
                            format!(
                                " {:>3}. {}  {}  {}",
                                i + 1,
                                pad_column(&sanitize_terminal(&a.title), title_w),
                                pad_column(&sanitize_terminal(&a.artist), 20),
                                year
                            )
                        })
                        .collect()
                })
                .unwrap_or_default(),
            TuiTab::Playlists => self
                .playlists
                .as_deref()
                .map(|playlists| {
                    playlists
                        .iter()
                        .enumerate()
                        .map(|(i, p)| {
                            let title_w = width.saturating_sub(32).max(16);
                            format!(
                                " {:>3}. {}  {}",
                                i + 1,
                                pad_column(&sanitize_terminal(&p.title), title_w),
                                pad_column(&sanitize_terminal(&p.curator), 22)
                            )
                        })
                        .collect()
                })
                .unwrap_or_default(),
            TuiTab::Queue => self
                .queue
                .iter()
                .enumerate()
                .map(|(i, entry)| {
                    let marker = if entry.current { "▶" } else { " " };
                    let dur = format_duration_ms(entry.duration_ms);
                    let title_w = width.saturating_sub(36).max(14);
                    format!(
                        " {marker} {:>2}. {}  {}  {:>5}",
                        i + 1,
                        pad_column(&sanitize_terminal(&entry.title), title_w),
                        pad_column(&sanitize_terminal(&entry.artist), 18),
                        dur
                    )
                })
                .collect(),
            TuiTab::Search => self
                .search_rows
                .iter()
                .map(|row| {
                    let title_w = width.saturating_sub(40).max(14);
                    match row {
                        SearchRow::Track(t) => {
                            let dur = format_duration_ms(t.duration_ms);
                            format!(
                                " [Song]     {}  {}  {:>5}",
                                pad_column(&sanitize_terminal(&t.title), title_w),
                                pad_column(&sanitize_terminal(&t.artist), 18),
                                dur
                            )
                        }
                        SearchRow::Album(a) => {
                            let year = a.release_year.map(|y| y.to_string()).unwrap_or_default();
                            format!(
                                " [Album]    {}  {}  {:>5}",
                                pad_column(&sanitize_terminal(&a.title), title_w),
                                pad_column(&sanitize_terminal(&a.artist), 18),
                                year
                            )
                        }
                        SearchRow::Playlist(p) => {
                            format!(
                                " [Playlist] {}  {}",
                                pad_column(&sanitize_terminal(&p.title), title_w),
                                pad_column(&sanitize_terminal(&p.curator), 24)
                            )
                        }
                    }
                })
                .collect(),
        }
    }
}

fn format_track_rows(tracks: &[Track], active_id: Option<&str>, width: usize) -> Vec<String> {
    // Marker and number (7), three gaps (6), artist, album and duration (5) share the row.
    let title_w = width.saturating_sub(52).max(14);
    let artist_w = 18;
    let album_w = 16;
    tracks
        .iter()
        .enumerate()
        .map(|(i, t)| {
            let marker = if active_id == Some(t.id.as_str()) {
                "▶"
            } else if !t.playable() {
                "×"
            } else {
                " "
            };
            let dur = format_duration_ms(t.duration_ms);
            format!(
                " {marker}{:>3}. {}  {}  {}  {:>5}",
                i + 1,
                pad_column(&sanitize_terminal(&t.title), title_w),
                pad_column(&sanitize_terminal(&t.artist), artist_w),
                pad_column(&sanitize_terminal(&t.album), album_w),
                dur
            )
        })
        .collect()
}

/// Strips ANSI CSI escape sequences (`\x1b[...m`, `\x1b[H`, `\x1b[2K`, etc.) for plain inspection.
#[cfg(test)]
pub fn strip_ansi(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' && chars.peek() == Some(&'[') {
            chars.next();
            for c in chars.by_ref() {
                if ('@'..='~').contains(&c) {
                    break;
                }
            }
            continue;
        }
        out.push(ch);
    }
    out
}

/// Runs the interactive TUI event loop on the current terminal until the user quits.
pub fn run_tui(
    _terminal: &TerminalGuard,
    backend: Box<dyn TuiBackend + Send>,
) -> Result<(), String> {
    let mut backend =
        PlayerWorker::spawn(backend).map_err(|e| format!("cannot start the player: {e}"))?;
    let mut app = TuiApp::new(backend.mode_label());
    app.init(&mut backend);

    let mut reader = KeyReader::new();
    let mut last_revision = None;
    let mut last_size = (0usize, 0usize);
    let mut needs_draw = true;

    let result = loop {
        if termination_signal().is_some() {
            break Ok(());
        }
        let size = terminal_size();
        if size != last_size {
            last_size = size;
            needs_draw = true;
        }

        needs_draw |= app.poll_loads(&mut backend);
        let revision = Some(backend.revision());
        if revision != last_revision {
            last_revision = revision;
            app.refresh_status(&mut backend);
            needs_draw = true;
        }

        if needs_draw {
            let frame = app.render_frame(size.0, size.1);
            if let Err(e) = write_frame(&frame) {
                break Err(format!("terminal write failed: {e}"));
            }
            needs_draw = false;
        }

        match reader.read_timeout(Duration::from_millis(60)) {
            Ok(Some(key)) => {
                app.handle_key(key, &mut backend);
                needs_draw = true;
                if app.should_quit {
                    break Ok(());
                }
            }
            Ok(None) => {}
            Err(e) => break Err(format!("terminal input error: {e}")),
        }
    };

    backend.shutdown();
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mock_backend() -> StandaloneTuiBackend {
        StandaloneTuiBackend::new(
            Arc::new(lyra_core::mock::MockCatalog::default()),
            Arc::new(lyra_core::mock::MockPlayback::default()),
            AudioDefaults::default(),
            true,
        )
    }

    /// Waits until everything the app asked for has loaded.
    fn settle(app: &mut TuiApp, backend: &mut dyn TuiBackend) {
        while app.loader.waiting.iter().any(Option::is_some) {
            let msg = app
                .loader
                .rx
                .recv_timeout(Duration::from_secs(10))
                .expect("a load never finished");
            if let Some(loaded) = app.loader.accept(msg) {
                app.apply(loaded, backend);
            }
        }
    }

    fn open(app: &mut TuiApp, backend: &mut dyn TuiBackend) {
        app.init(backend);
        settle(app, backend);
    }

    fn press(app: &mut TuiApp, key: Key, backend: &mut dyn TuiBackend) {
        app.handle_key(key, backend);
        settle(app, backend);
    }

    #[test]
    fn tui_navigation_tabs_drilldown_playback_and_controls() {
        let mut backend = mock_backend();
        let mut app = TuiApp::new(backend.mode_label());
        open(&mut app, &mut backend);

        // Initial tab is Songs with 100 mock tracks.
        assert_eq!(app.tab, TuiTab::Songs);
        assert_eq!(app.current_len(), 100);
        assert_eq!(app.selected, 0);

        // Navigate down/up, End/Home, and play selected song.
        press(&mut app, Key::Char('j'), &mut backend);
        press(&mut app, Key::Down, &mut backend);
        assert_eq!(app.selected, 2);
        press(&mut app, Key::Char('k'), &mut backend);
        assert_eq!(app.selected, 1);

        // Play song #2 (index 1).
        press(&mut app, Key::Enter, &mut backend);
        assert_eq!(app.now_playing.state, "Playing");
        assert!(app.now_playing.title.is_some());
        assert_eq!(
            app.now_playing.quality.as_ref().map(|q| q.label.as_str()),
            Some("24-bit/48 kHz ALAC")
        );

        // Space toggles pause/resume.
        press(&mut app, Key::Char(' '), &mut backend);
        assert_eq!(app.now_playing.state, "Paused");
        press(&mut app, Key::Char(' '), &mut backend);
        assert_eq!(app.now_playing.state, "Playing");

        // Next track & volume adjustment.
        let first_id = app.now_playing.track_id.clone();
        press(&mut app, Key::Char('n'), &mut backend);
        assert_ne!(app.now_playing.track_id, first_id);
        press(&mut app, Key::Char('+'), &mut backend);
        assert!((app.now_playing.volume - 0.85).abs() < 1e-6);
        press(&mut app, Key::Char('-'), &mut backend);
        press(&mut app, Key::Char('-'), &mut backend);
        assert!((app.now_playing.volume - 0.75).abs() < 1e-6);

        // Switch to Queue tab (5) and inspect upcoming tracks.
        press(&mut app, Key::Char('5'), &mut backend);
        assert_eq!(app.tab, TuiTab::Queue);
        assert!(!app.queue.is_empty());
        assert!(app.queue[0].current);

        // Switch to Albums (2), drill into album-0, then go back via Esc.
        press(&mut app, Key::Char('2'), &mut backend);
        assert_eq!(app.tab, TuiTab::Albums);
        assert_eq!(app.current_len(), 10);
        press(&mut app, Key::Enter, &mut backend);
        assert!(matches!(app.detail, Some(DetailView::Album { .. })));
        press(&mut app, Key::Esc, &mut backend);
        assert!(app.detail.is_none());
        assert_eq!(app.tab, TuiTab::Albums);

        // Switch to Playlists (3) and Favorites (4).
        press(&mut app, Key::Char('3'), &mut backend);
        assert_eq!(app.tab, TuiTab::Playlists);
        assert!(!app.playlists.as_ref().unwrap().is_empty());
        press(&mut app, Key::Char('4'), &mut backend);
        assert_eq!(app.tab, TuiTab::Favorites);

        // Quit sets should_quit.
        assert!(!app.should_quit);
        press(&mut app, Key::Char('q'), &mut backend);
        assert!(app.should_quit);
    }

    #[test]
    fn tui_search_input_and_rendering_buffers_work_headlessly() {
        let mut backend = mock_backend();
        let mut app = TuiApp::new(backend.mode_label());
        open(&mut app, &mut backend);

        // Press '/' to enter search editing, type "Neonx", Backspace, Enter.
        press(&mut app, Key::Char('/'), &mut backend);
        assert_eq!(app.tab, TuiTab::Search);
        assert!(app.search_editing);
        for ch in ['N', 'e', 'o', 'n', 'x'] {
            press(&mut app, Key::Char(ch), &mut backend);
        }
        press(&mut app, Key::Backspace, &mut backend);
        assert_eq!(app.search_query, "Neon");
        press(&mut app, Key::Enter, &mut backend);
        assert!(!app.search_editing);
        assert!(!app.search_rows.is_empty());

        // Play first search result (a song).
        press(&mut app, Key::Enter, &mut backend);
        assert_eq!(app.now_playing.state, "Playing");

        // Render at standard 100x24 size and inspect plain lines.
        let frame = app.render_frame(100, 24);
        let plain = strip_ansi(&frame);
        let lines: Vec<&str> = plain.lines().collect();
        assert_eq!(lines.len(), 24, "expected exact 24 rendered rows");
        assert!(lines[0].contains("LYRA (MOCK)"));
        assert!(lines[1].contains("Search: Neon"));
        assert!(plain.contains("[Song]"));
        assert!(plain.contains("24-bit/48 kHz ALAC"));
        assert!(plain.contains("Vol 80%"));
        assert!(lines[23].contains("[q] Quit"));

        // Also verify narrow 48x12 viewport does not panic, preserves height, and scrolls on G/g.
        press(&mut app, Key::Char('1'), &mut backend);
        // Song rows fit the width, so the duration at the end is not cut off.
        let songs = strip_ansi(&app.render_frame(100, 24));
        let first = songs.lines().find(|l| l.contains("Signal")).unwrap();
        assert!(first.trim_end().ends_with("2:30"), "{first}");
        press(&mut app, Key::Char('G'), &mut backend);
        let small = strip_ansi(&app.render_frame(48, 12));
        assert_eq!(small.lines().count(), 12);
        assert_eq!(app.selected, 99);
        assert!(app.scroll > 0);
        press(&mut app, Key::Char('g'), &mut backend);
        let _ = app.render_frame(48, 12);
        assert_eq!(app.selected, 0);
        assert_eq!(app.scroll, 0);
    }

    #[test]
    fn tui_displays_search_errors_instead_of_no_results() {
        let mut backend = mock_backend();
        let mut app = TuiApp::new(backend.mode_label());
        open(&mut app, &mut backend);
        press(&mut app, Key::Char('/'), &mut backend);
        app.search_query = "Daft".into();
        app.search_editing = false;
        let failed = Err("catalog timeout (HTTP 503)".into());
        app.apply(Loaded::Search("Daft".into(), failed), &mut backend);

        let plain = strip_ansi(&app.render_frame(100, 24));
        assert!(
            plain.contains("Search error: catalog timeout (HTTP 503)"),
            "expected search error on Search tab, got:\n{plain}"
        );
        assert!(
            !plain.contains("No matching results."),
            "must not hide search error as no results:\n{plain}"
        );
    }

    #[test]
    fn lists_fill_in_page_by_page_and_the_screen_never_waits() {
        let song = |id: &str| Track {
            id: id.into(),
            title: format!("Song {id}"),
            ..Track::default()
        };
        let mut app = TuiApp::new("MOCK");
        app.loader.waiting[Slot::Songs as usize] = Some(1);
        app.songs_reloading = true;
        let pb = Arc::new(ScriptedPlayback::new(PlayerState::Idle, None));
        let mut backend = StandaloneTuiBackend::new(
            Arc::new(lyra_core::mock::MockCatalog::default()),
            pb,
            AudioDefaults::default(),
            true,
        );
        let page = |app: &mut TuiApp, backend: &mut StandaloneTuiBackend, ticket, loaded| {
            app.loader
                .tx
                .send(LoadMsg {
                    slot: Slot::Songs,
                    ticket,
                    loaded,
                })
                .unwrap();
            app.poll_loads(backend)
        };
        assert!(strip_ansi(&app.render_frame(100, 24)).contains("Loading…"));

        assert!(page(
            &mut app,
            &mut backend,
            1,
            Loaded::Songs(vec![song("1")])
        ));
        let plain = strip_ansi(&app.render_frame(100, 24));
        assert!(plain.contains("Song 1"), "{plain}");
        assert!(plain.contains("(1, loading more…)"), "{plain}");

        // Songs that arrive after one from the list was started join its queue.
        app.activate_selected(&mut backend);
        assert_eq!(backend.queue().unwrap().len(), 1);

        // An answer to a replaced load is dropped.
        assert!(!page(
            &mut app,
            &mut backend,
            0,
            Loaded::Songs(vec![song("old")])
        ));
        assert!(page(
            &mut app,
            &mut backend,
            1,
            Loaded::Songs(vec![song("2")])
        ));
        assert!(page(&mut app, &mut backend, 1, Loaded::SongsEnd(Ok(()))));
        let plain = strip_ansi(&app.render_frame(100, 24));
        assert!(plain.contains("Library Songs (2)"), "{plain}");

        let queued = |backend: &mut StandaloneTuiBackend| -> Vec<String> {
            let queue = backend.queue().unwrap();
            queue.into_iter().map(|entry| entry.id).collect()
        };
        assert_eq!(queued(&mut backend), ["1", "2"]);

        // Reloading keeps the list until the first new page, and a failure keeps it too.
        app.loader.waiting[Slot::Songs as usize] = Some(2);
        app.songs_reloading = true;
        assert_eq!(app.current_len(), 2);
        assert!(page(
            &mut app,
            &mut backend,
            2,
            Loaded::SongsEnd(Err("offline".into()))
        ));
        assert_eq!(app.current_len(), 2);
        assert_eq!(app.notice.as_deref(), Some("offline"));

        // A song started from the old list during a reload already has the whole list queued.
        app.loader.waiting[Slot::Songs as usize] = Some(3);
        app.songs_reloading = true;
        app.activate_selected(&mut backend);
        let all = Loaded::Songs(vec![song("1"), song("2")]);
        assert!(page(&mut app, &mut backend, 3, all));
        assert_eq!(queued(&mut backend), ["1", "2"]);
    }

    #[test]
    fn the_player_worker_answers_at_once_while_a_song_starts() {
        let (release, gate) = mpsc::channel();
        let pb = Arc::new(ScriptedPlayback {
            gate: std::sync::Mutex::new(Some(gate)),
            ..ScriptedPlayback::new(PlayerState::Idle, None)
        });
        let backend = StandaloneTuiBackend::new(
            Arc::new(lyra_core::mock::MockCatalog::default()),
            Arc::clone(&pb) as Arc<dyn Playback>,
            AudioDefaults::default(),
            true,
        );
        let mut worker = PlayerWorker::spawn(Box::new(backend)).unwrap();
        let mut app = TuiApp::new(worker.mode_label());
        open(&mut app, &mut worker);
        let wait_for = |app: &mut TuiApp, worker: &mut PlayerWorker, state: &str| {
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            while app.now_playing.state != state {
                assert!(std::time::Instant::now() < deadline, "never became {state}");
                std::thread::sleep(Duration::from_millis(5));
                app.refresh_status(worker);
            }
        };

        // `play` is blocked, yet the song shows as loading and keys still work.
        press(&mut app, Key::Enter, &mut worker);
        wait_for(&mut app, &mut worker, "Loading");
        assert!(app.now_playing.title.is_some());
        press(&mut app, Key::Char('2'), &mut worker);
        assert_eq!(app.current_len(), 10);

        release.send(()).unwrap();
        wait_for(&mut app, &mut worker, "Playing");
        assert_eq!(pb.play_calls.lock().unwrap().len(), 1);
        worker.shutdown();
    }

    struct ScriptedPlayback {
        state: std::sync::Mutex<PlayerState>,
        fail_track_id: std::sync::Mutex<Option<String>>,
        play_calls: std::sync::Mutex<Vec<String>>,
        /// `play` waits for this once.
        gate: std::sync::Mutex<Option<mpsc::Receiver<()>>>,
    }

    impl ScriptedPlayback {
        fn new(state: PlayerState, fail_track_id: Option<&str>) -> Self {
            Self {
                state: std::sync::Mutex::new(state),
                fail_track_id: std::sync::Mutex::new(fail_track_id.map(str::to_string)),
                play_calls: std::sync::Mutex::new(Vec::new()),
                gate: std::sync::Mutex::new(None),
            }
        }
    }

    impl Playback for ScriptedPlayback {
        fn play(
            &self,
            track: &Track,
            _pref: PlaybackPref,
            _start_ms: u64,
        ) -> lyra_core::Result<StreamQuality> {
            self.play_calls.lock().unwrap().push(track.id.clone());
            if let Some(gate) = self.gate.lock().unwrap().take() {
                let _ = gate.recv();
            }
            if self.fail_track_id.lock().unwrap().as_deref() == Some(track.id.as_str()) {
                return Err(lyra_core::Error::Network("stream failed".into()));
            }
            *self.state.lock().unwrap() = PlayerState::Playing;
            Ok(StreamQuality {
                codec: "alac".into(),
                sample_rate: Some(48_000),
                bit_depth: Some(24),
                bitrate_kbps: None,
                channels: Some(2),
                spatial: false,
            })
        }
        fn pause(&self) -> lyra_core::Result<()> {
            Ok(())
        }
        fn resume(&self) -> lyra_core::Result<()> {
            Ok(())
        }
        fn stop(&self) -> lyra_core::Result<()> {
            Ok(())
        }
        fn seek(&self, _position_ms: u64) -> lyra_core::Result<()> {
            Ok(())
        }
        fn set_volume(&self, _volume: u8) -> lyra_core::Result<()> {
            Ok(())
        }
        fn status(&self) -> lyra_core::Result<lyra_core::PlayerStatus> {
            Ok(lyra_core::PlayerStatus {
                state: *self.state.lock().unwrap(),
                ..Default::default()
            })
        }
        fn prefetch(&self, _upcoming: &[Track], _pref: PlaybackPref) -> lyra_core::Result<()> {
            Ok(())
        }
        fn lossless_status(&self) -> lyra_core::Result<lyra_core::LosslessStatus> {
            Ok(lyra_core::LosslessStatus::default())
        }
        fn drm_sign_in(
            &self,
            _apple_id: &str,
            _password: &str,
        ) -> lyra_core::Result<lyra_core::DrmAuthStep> {
            Ok(lyra_core::DrmAuthStep::Done)
        }
        fn drm_submit_code(&self, _code: &str) -> lyra_core::Result<lyra_core::DrmAuthStep> {
            Ok(lyra_core::DrmAuthStep::Done)
        }
        fn drm_sign_out(&self) -> lyra_core::Result<()> {
            Ok(())
        }
        fn set_credentials(&self, _creds: &lyra_core::Credentials) -> lyra_core::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn tui_displays_playback_errors_in_status_bar_and_guards_failed_auto_advance() {
        let catalog = Arc::new(lyra_core::mock::MockCatalog::default());
        let songs = catalog.library_songs(0).unwrap();
        let playable: Vec<Track> = songs.into_iter().filter(Track::playable).collect();
        let first_id = playable[0].id.clone();
        let second_id = playable[1].id.clone();

        let pb = Arc::new(ScriptedPlayback::new(PlayerState::Idle, Some(&second_id)));
        let mut backend = StandaloneTuiBackend::new(
            catalog,
            Arc::clone(&pb) as Arc<dyn Playback>,
            AudioDefaults::default(),
            true,
        );
        let mut app = TuiApp::new(backend.mode_label());
        open(&mut app, &mut backend);

        // Play track 0 -> succeeds.
        backend.play_tracks(playable, 0).unwrap();
        app.refresh_status(&mut backend);
        assert_eq!(app.now_playing.state, "Playing");

        // Simulate track 0 finishing; track 1 will fail to start.
        *pb.state.lock().unwrap() = PlayerState::Ended;
        for _ in 0..5 {
            backend.tick();
        }
        app.refresh_status(&mut backend);

        // Auto-advance must have attempted track 1 exactly ONCE (no 250 ms spin loop).
        let calls = pb.play_calls.lock().unwrap().clone();
        assert_eq!(calls, vec![first_id, second_id]);

        let plain = strip_ansi(&app.render_frame(100, 24));
        assert!(
            plain.contains("! Playback error: Auto-advance failed"),
            "expected playback error in status bar, got:\n{plain}"
        );
        assert!(
            !plain.contains("Stopped — Nothing playing"),
            "must not silently show Stopped on playback error:\n{plain}"
        );

        // Also check direct PlayerState::Error from playback backend surfaces as Playback error.
        let err_pb = Arc::new(ScriptedPlayback::new(PlayerState::Error, None));
        let mut err_backend = StandaloneTuiBackend::new(
            Arc::new(lyra_core::mock::MockCatalog::default()),
            err_pb,
            AudioDefaults::default(),
            true,
        );
        let mut err_app = TuiApp::new(err_backend.mode_label());
        open(&mut err_app, &mut err_backend);
        let err_plain = strip_ansi(&err_app.render_frame(100, 24));
        assert!(
            err_plain.contains("! Playback error"),
            "expected PlayerState::Error in status bar, got:\n{err_plain}"
        );
    }

    #[test]
    fn tui_unavailable_track_shows_notice_instead_of_playing_index_zero() {
        let mut backend = mock_backend();
        let mut app = TuiApp::new(backend.mode_label());
        open(&mut app, &mut backend);

        // Open Albums -> album-0, where index 2 is Availability::Unavailable in MockCatalog.
        press(&mut app, Key::Char('2'), &mut backend);
        press(&mut app, Key::Enter, &mut backend);
        assert!(matches!(app.detail, Some(DetailView::Album { .. })));

        press(&mut app, Key::Down, &mut backend);
        press(&mut app, Key::Down, &mut backend);
        assert_eq!(app.selected, 2);

        press(&mut app, Key::Enter, &mut backend);
        assert_eq!(
            app.now_playing.state, "Stopped",
            "must not silently play index 0 when pressing Enter on an unavailable track"
        );
        assert_eq!(app.now_playing.track_id, None);
        let plain = strip_ansi(&app.render_frame(100, 24));
        assert!(
            plain.contains("is unavailable"),
            "expected unavailable notice in DetailView, got:\n{plain}"
        );
    }

    #[derive(Default)]
    struct RecordingRemote {
        played: std::sync::Mutex<Vec<(Vec<String>, usize)>>,
        queue_entries: std::sync::Mutex<Vec<QueueEntry>>,
    }

    impl RemoteControl for RecordingRemote {
        fn play(&self) -> Result<(), String> {
            Ok(())
        }
        fn play_tracks(&self, track_ids: &[String], start: usize) -> Result<(), String> {
            self.played
                .lock()
                .unwrap()
                .push((track_ids.to_vec(), start));
            Ok(())
        }
        fn pause(&self) -> Result<(), String> {
            Ok(())
        }
        fn toggle(&self) -> Result<(), String> {
            Ok(())
        }
        fn next(&self) -> Result<(), String> {
            Ok(())
        }
        fn prev(&self) -> Result<(), String> {
            Ok(())
        }
        fn stop(&self) -> Result<(), String> {
            Ok(())
        }
        fn seek(&self, _target: SeekTarget) -> Result<(), String> {
            Ok(())
        }
        fn set_volume(&self, _target: VolumeTarget) -> Result<u8, String> {
            Ok(80)
        }
        fn status(&self) -> Result<ControlStatus, String> {
            Ok(ControlStatus {
                state: "Stopped".into(),
                volume: 0.8,
                ..ControlStatus::default()
            })
        }
        fn queue(&self) -> Result<Vec<QueueEntry>, String> {
            Ok(self.queue_entries.lock().unwrap().clone())
        }
    }

    #[test]
    fn remote_tui_sends_full_list_and_start_index_via_play_tracks() {
        let remote = RecordingRemote::default();
        *remote.queue_entries.lock().unwrap() = vec![
            QueueEntry {
                id: "q1".into(),
                title: "One".into(),
                artist: "A".into(),
                album: "Alb".into(),
                duration_ms: 180_000,
                current: true,
            },
            QueueEntry {
                id: "q2".into(),
                title: "Two".into(),
                artist: "A".into(),
                album: "Alb".into(),
                duration_ms: 180_000,
                current: false,
            },
        ];
        let catalog = Arc::new(lyra_core::mock::MockCatalog::default());
        let mut backend = RemoteTuiBackend::new(remote, catalog);
        let mut app = TuiApp::new(backend.mode_label());
        open(&mut app, &mut backend);

        // Open album-0 (10 tracks; indices 2 and 3 are Unavailable/Unreleased -> 8 playable).
        press(&mut app, Key::Char('2'), &mut backend);
        press(&mut app, Key::Enter, &mut backend);

        // Pressing Enter on index 2 (unavailable) or index 3 (unreleased) sends zero remote calls.
        press(&mut app, Key::Down, &mut backend);
        press(&mut app, Key::Down, &mut backend);
        press(&mut app, Key::Enter, &mut backend);
        assert!(backend.remote.played.lock().unwrap().is_empty());

        press(&mut app, Key::Down, &mut backend);
        press(&mut app, Key::Enter, &mut backend);
        assert!(backend.remote.played.lock().unwrap().is_empty());

        // Moving to index 4 (playable -> mapped index 2 among playable tracks) sends full list!
        press(&mut app, Key::Down, &mut backend);
        press(&mut app, Key::Enter, &mut backend);
        {
            let calls = backend.remote.played.lock().unwrap();
            assert_eq!(calls.len(), 1);
            assert_eq!(calls[0].0.len(), 8);
            assert_eq!(calls[0].1, 2);
            assert_eq!(calls[0].0[2], "170000000004");
        }

        // Queue tab index 1 preserves the full queue via PlayTracks.
        press(&mut app, Key::Char('5'), &mut backend);
        press(&mut app, Key::Down, &mut backend);
        press(&mut app, Key::Enter, &mut backend);
        {
            let calls = backend.remote.played.lock().unwrap();
            assert_eq!(calls.len(), 2);
            assert_eq!(calls[1], (vec!["q1".into(), "q2".into()], 1));
        }
    }

    #[test]
    fn tui_sanitizes_control_characters_in_rendered_frames() {
        let mut app = TuiApp::new("MOCK");
        app.songs = Some(vec![Track {
            id: "1".into(),
            title: "\x1b]0;evil\x07Track\u{009b}2J".into(),
            artist: "Bad\r\nArtist\x7f".into(),
            album: "Alb\x00um\u{0085}".into(),
            duration_ms: 180_000,
            ..Track::default()
        }]);
        app.now_playing = ControlStatus {
            state: "Playing".into(),
            track_id: Some("1".into()),
            title: Some("\x1b[31mInjected\x1b[0m".into()),
            artist: Some("Art\x07ist".into()),
            album: Some("Alb\u{009d}um".into()),
            position_ms: 10_000,
            duration_ms: 180_000,
            volume: 0.7,
            ..ControlStatus::default()
        };

        let plain = strip_ansi(&app.render_frame(100, 24));
        assert!(!plain.contains('\x1b'));
        assert!(!plain.contains('\x07'));
        assert!(!plain.contains('\x7f'));
        assert!(!plain.contains('\u{009b}'));
        assert!(!plain.contains('\u{009d}'));
        assert!(!plain.contains('\u{0085}'));
        assert!(!plain.contains('\0'));
        assert!(plain.contains("Track2J"));
        assert!(plain.contains("BadArtist"));
    }
}
