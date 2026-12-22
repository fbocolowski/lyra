//! Standalone headless catalog & playback runner (`--standalone` / `--mock`).
//!
//! Catalog-only commands (`search`, `library`, `album`, `playlist`, `artist`, `lyrics`) never
//! initialize `NativePlayback`, so they never contend for FairPlay's exclusive `session.lock`
//! even while the Lyra GUI is running.

use std::io::{self, IsTerminal, Write};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[cfg(feature = "real")]
use lyra_core::Credentials;
use lyra_core::{
    Album, Artist, Catalog, Error as CoreError, Playback, PlayerState, Playlist, SearchResults,
    StreamQuality, Track,
};
use serde::Serialize;

use crate::cli::{Command, LibraryCategory, SearchType};
#[cfg(feature = "real")]
use crate::creds;
use crate::creds::AudioDefaults;
use crate::format::{
    format_album_detail_human, format_albums_human, format_artist_detail_human,
    format_artists_human, format_duration_ms, format_lyrics_human, format_playlist_detail_human,
    format_playlists_human, format_progress_bar, format_search_human, format_tracks_human,
    sanitize_terminal, state_icon, truncate_text,
};
use crate::term::{Key, KeyReader, TerminalGuard, terminal_size, termination_signal};

const MAX_LIBRARY_SONG_PAGES: usize = 20;

/// Filtered search payload emitted by `search --json`.
#[derive(Serialize)]
struct SearchJsonOutput<'a> {
    query: &'a str,
    songs: &'a [Track],
    albums: &'a [Album],
    artists: &'a [Artist],
    playlists: &'a [Playlist],
}

/// Summary emitted by non-interactive `--mock play <id> --json`.
#[derive(Serialize)]
struct PlayJsonOutput<'a> {
    label: &'a str,
    track: &'a Track,
    quality: Option<String>,
    queue_len: usize,
}

/// Standalone headless backend holding catalog and lazily-initialized playback.
pub struct Standalone {
    catalog: Arc<dyn Catalog>,
    playback: Option<Arc<dyn Playback>>,
    #[cfg(feature = "real")]
    creds: Credentials,
    mock: bool,
    defaults: AudioDefaults,
    native_started: bool,
}

impl Standalone {
    /// Creates an offline mock backend (`MockCatalog` + `MockPlayback`).
    pub fn new_mock() -> Self {
        Self {
            catalog: Arc::new(lyra_core::mock::MockCatalog::default()),
            playback: Some(Arc::new(lyra_core::mock::MockPlayback::default())),
            #[cfg(feature = "real")]
            creds: Credentials::default(),
            mock: true,
            defaults: AudioDefaults::default(),
            native_started: false,
        }
    }

    /// Creates a real Apple Music backend using saved credentials (if present).
    /// Playback (`NativePlayback`) is initialized lazily on first playback call so catalog-only
    /// commands do not acquire FairPlay's `session.lock`.
    #[cfg(feature = "real")]
    pub fn new_real() -> Self {
        let creds = creds::load_credentials().unwrap_or_default();
        let apple = lyra_apple::AppleMusic::new(creds.clone());
        Self {
            catalog: Arc::new(apple),
            playback: None,
            creds,
            mock: false,
            defaults: creds::load_audio_defaults(),
            native_started: false,
        }
    }

    /// Selects mock or real backend according to `--mock` and compiled features.
    pub fn new(mock: bool) -> Self {
        #[cfg(feature = "real")]
        if !mock {
            return Self::new_real();
        }
        let _ = mock;
        Self::new_mock()
    }

    pub fn catalog(&self) -> Arc<dyn Catalog> {
        Arc::clone(&self.catalog)
    }

    pub fn audio_defaults(&self) -> AudioDefaults {
        self.defaults
    }

    pub fn is_mock(&self) -> bool {
        self.mock
    }

    /// Whether `lyra_player::NativePlayback` was started in this process (requires
    /// `lyra_player::exit(code)` on exit so FairPlay tears down cleanly).
    pub fn native_playback_started(&self) -> bool {
        self.native_started
    }

    /// Returns the playback backend, lazily starting `NativePlayback` in real mode.
    pub fn ensure_playback(&mut self) -> Result<Arc<dyn Playback>, String> {
        if let Some(pb) = &self.playback {
            return Ok(Arc::clone(pb));
        }
        #[cfg(feature = "real")]
        {
            let native = Arc::new(lyra_player::NativePlayback::new());
            self.native_started = true;
            if self.creds.signed_in() {
                if let Err(e) = native.set_credentials(&self.creds) {
                    log::warn!("failed to apply credentials to playback: {e}");
                }
            } else if let Ok(dev) = lyra_apple::AppleMusic::fetch_developer_token() {
                let mut creds = self.creds.clone();
                creds.developer_token = dev;
                let _ = native.set_credentials(&creds);
            }
            let pb: Arc<dyn Playback> = native;
            self.playback = Some(Arc::clone(&pb));
            Ok(pb)
        }
        #[cfg(not(feature = "real"))]
        {
            let pb: Arc<dyn Playback> = Arc::new(lyra_core::mock::MockPlayback::default());
            self.playback = Some(Arc::clone(&pb));
            Ok(pb)
        }
    }

    /// Executes a catalog / library CLI command and returns formatted output.
    pub fn run_catalog_command(&self, command: &Command, json: bool) -> Result<String, String> {
        match command {
            Command::Search { query, kind, limit } => {
                let results = self.catalog.search(query).map_err(format_core_err)?;
                format_search_output(query, &results, *kind, *limit, json)
            }
            Command::Library { category } => self.run_library_command(*category, json),
            Command::Album { id } => {
                let album = self.catalog.album(id).map_err(format_core_err)?;
                if json {
                    to_pretty_json(&album)
                } else {
                    Ok(format_album_detail_human(&album))
                }
            }
            Command::Playlist { id } => {
                let playlist = self.catalog.playlist(id).map_err(format_core_err)?;
                if json {
                    to_pretty_json(&playlist)
                } else {
                    Ok(format_playlist_detail_human(&playlist))
                }
            }
            Command::Artist { id } => {
                let artist = self.catalog.artist(id).map_err(format_core_err)?;
                if json {
                    to_pretty_json(&artist)
                } else {
                    Ok(format_artist_detail_human(&artist))
                }
            }
            Command::Lyrics { track_id } => {
                let lyrics = self.catalog.lyrics(track_id).map_err(format_core_err)?;
                if json {
                    to_pretty_json(&lyrics)
                } else {
                    Ok(format_lyrics_human(&lyrics))
                }
            }
            _ => Err("not a catalog command".to_string()),
        }
    }

    fn run_library_command(&self, category: LibraryCategory, json: bool) -> Result<String, String> {
        match category {
            LibraryCategory::Songs => {
                let songs = fetch_library_songs(self.catalog.as_ref())?;
                if json {
                    to_pretty_json(&songs)
                } else {
                    Ok(format_tracks_human("Library Songs", &songs))
                }
            }
            LibraryCategory::Albums => {
                let albums = self.catalog.library_albums().map_err(format_core_err)?;
                if json {
                    to_pretty_json(&albums)
                } else {
                    Ok(format_albums_human("Library Albums", &albums))
                }
            }
            LibraryCategory::Artists => {
                let artists = self.catalog.library_artists().map_err(format_core_err)?;
                if json {
                    to_pretty_json(&artists)
                } else {
                    Ok(format_artists_human("Library Artists", &artists))
                }
            }
            LibraryCategory::Playlists => {
                let playlists = self.catalog.library_playlists().map_err(format_core_err)?;
                if json {
                    to_pretty_json(&playlists)
                } else {
                    Ok(format_playlists_human("Library Playlists", &playlists))
                }
            }
            LibraryCategory::Favorites => {
                let tracks = fetch_favorites(self.catalog.as_ref())?;
                if json {
                    to_pretty_json(&tracks)
                } else {
                    Ok(format_tracks_human("Favorite Songs", &tracks))
                }
            }
        }
    }

    /// Plays a track, album, or playlist headlessly with a live terminal status bar and keyboard
    /// controls (`Space`, `n`, `p`, `Left`/`Right`, `+`/`-`, `q`).
    pub fn play_target(&mut self, target: &str, json: bool) -> Result<String, String> {
        let (label, tracks) = resolve_play_target(self.catalog.as_ref(), target)?;
        let pb = self.ensure_playback()?;
        let pref = self.defaults.pref;
        let mut volume = self.defaults.volume_pct;
        let _ = pb.set_volume(volume);

        let first_quality = pb.play(&tracks[0], pref, 0).map_err(format_core_err)?;
        prefetch_upcoming(&pb, &tracks, 0, pref);

        // Non-TTY execution: in mock mode return immediate structured/text output so scripted runs
        // and unit tests complete deterministically; in real mode stream until the queue finishes.
        if !io::stdout().is_terminal() {
            if self.mock {
                let out = if json {
                    to_pretty_json(&PlayJsonOutput {
                        label: &label,
                        track: &tracks[0],
                        quality: Some(first_quality.label()),
                        queue_len: tracks.len(),
                    })?
                } else {
                    format!(
                        "▶ Playing {} — {} ({}) [{}]\n",
                        sanitize_terminal(&tracks[0].title),
                        sanitize_terminal(&tracks[0].artist),
                        sanitize_terminal(&first_quality.label()),
                        sanitize_terminal(&tracks[0].id)
                    )
                };
                let _ = pb.stop();
                return Ok(out);
            }
            return play_non_tty_loop(&pb, &tracks, pref, first_quality);
        }

        run_live_player_bar(&pb, &label, &tracks, pref, &mut volume, first_quality)?;
        Ok(String::new())
    }
}

fn format_search_output(
    query: &str,
    results: &SearchResults,
    kind: SearchType,
    limit: usize,
    json: bool,
) -> Result<String, String> {
    if !json {
        return Ok(format_search_human(results, kind, limit));
    }
    let songs = if matches!(kind, SearchType::All | SearchType::Songs) {
        &results.songs[..results.songs.len().min(limit)]
    } else {
        &[]
    };
    let albums = if matches!(kind, SearchType::All | SearchType::Albums) {
        &results.albums[..results.albums.len().min(limit)]
    } else {
        &[]
    };
    let artists = if matches!(kind, SearchType::All | SearchType::Artists) {
        &results.artists[..results.artists.len().min(limit)]
    } else {
        &[]
    };
    let playlists = if matches!(kind, SearchType::All | SearchType::Playlists) {
        &results.playlists[..results.playlists.len().min(limit)]
    } else {
        &[]
    };
    to_pretty_json(&SearchJsonOutput {
        query,
        songs,
        albums,
        artists,
        playlists,
    })
}

pub fn fetch_library_songs(catalog: &dyn Catalog) -> Result<Vec<Track>, String> {
    let mut all = Vec::new();
    let mut offset = 0usize;
    for _ in 0..MAX_LIBRARY_SONG_PAGES {
        let page = catalog.library_songs(offset).map_err(format_core_err)?;
        if page.is_empty() {
            break;
        }
        offset += page.len();
        all.extend(page);
    }
    Ok(all)
}

/// Resolves the user's Apple-managed "Favorite Songs" / "Favourite Songs" library playlist.
pub fn fetch_favorites(catalog: &dyn Catalog) -> Result<Vec<Track>, String> {
    let playlists = catalog.library_playlists().map_err(format_core_err)?;
    let Some(fav) = playlists.iter().find(|p| is_favorite_songs_playlist(p)) else {
        return Ok(Vec::new());
    };
    match catalog.playlist(&fav.id) {
        Ok(full) => Ok(full.tracks),
        Err(_) => Ok(fav.tracks.clone()),
    }
}

pub fn is_favorite_songs_playlist(p: &Playlist) -> bool {
    if !p.is_library {
        return false;
    }
    let title = p.title.trim();
    title.eq_ignore_ascii_case("Favorite Songs") || title.eq_ignore_ascii_case("Favourite Songs")
}

/// Resolves a track, album, or playlist ID into `(display_label, playable_tracks)`.
pub fn resolve_play_target(
    catalog: &dyn Catalog,
    raw_target: &str,
) -> Result<(String, Vec<Track>), String> {
    let id = raw_target.trim();
    if id.is_empty() {
        return Err("play target ID cannot be empty".to_string());
    }

    let order: [&str; 3] = if id.starts_with("pl.")
        || id.starts_with("p.")
        || id.starts_with("pl-")
        || id.starts_with("mfy-")
    {
        ["playlist", "album", "song"]
    } else if id.starts_with("album-") || id.starts_with("l.") {
        ["album", "playlist", "song"]
    } else {
        ["song", "album", "playlist"]
    };

    let mut last_err: Option<CoreError> = None;
    for kind in order {
        match kind {
            "song" => match catalog.song(id) {
                Ok(track) => {
                    if !track.playable() {
                        return Err(format!("track `{id}` is unavailable"));
                    }
                    let label = format!("{} — {}", track.title, track.artist);
                    return Ok((label, vec![track]));
                }
                Err(CoreError::NotFound) if lyra_core::is_library_song_id(id) => {
                    if let Ok(songs) = fetch_library_songs(catalog)
                        && let Some(track) = songs
                            .into_iter()
                            .find(|t| t.id == id || t.cloud_id.as_deref() == Some(id))
                    {
                        if !track.playable() {
                            return Err(format!("track `{id}` is unavailable"));
                        }
                        let label = format!("{} — {}", track.title, track.artist);
                        return Ok((label, vec![track]));
                    }
                    last_err = Some(CoreError::NotFound);
                }
                Err(e) => last_err = Some(e),
            },
            "album" => match catalog.album(id) {
                Ok(album) => {
                    let tracks: Vec<Track> =
                        album.tracks.into_iter().filter(Track::playable).collect();
                    if tracks.is_empty() {
                        return Err(format!("album `{id}` has no playable tracks"));
                    }
                    let label = format!("{} — {}", album.title, album.artist);
                    return Ok((label, tracks));
                }
                Err(e) => last_err = Some(e),
            },
            "playlist" => match catalog.playlist(id) {
                Ok(playlist) => {
                    let tracks: Vec<Track> = playlist
                        .tracks
                        .into_iter()
                        .filter(Track::playable)
                        .collect();
                    if tracks.is_empty() {
                        return Err(format!("playlist `{id}` has no playable tracks"));
                    }
                    return Ok((playlist.title, tracks));
                }
                Err(e) => last_err = Some(e),
            },
            _ => {}
        }
    }

    match last_err {
        Some(CoreError::NotFound) | None => {
            Err(format!("could not find track, album, or playlist `{id}`"))
        }
        Some(err) => Err(format_core_err(err)),
    }
}

fn prefetch_upcoming(
    pb: &Arc<dyn Playback>,
    tracks: &[Track],
    idx: usize,
    pref: lyra_core::PlaybackPref,
) {
    if idx + 1 >= tracks.len() {
        let _ = pb.prefetch(&[], pref);
        return;
    }
    // Avoid prefetching an identical consecutive track ID (let `Ended` handle it cleanly).
    if tracks[idx + 1].id == tracks[idx].id {
        let _ = pb.prefetch(&[], pref);
        return;
    }
    let end = tracks.len().min(idx + 3);
    let mut slice_end = idx + 1;
    while slice_end < end {
        if slice_end > idx + 1 && tracks[slice_end].id == tracks[slice_end - 1].id {
            break;
        }
        slice_end += 1;
    }
    let _ = pb.prefetch(&tracks[idx + 1..slice_end], pref);
}

/// Detects a seamless backend track advance (`idx -> idx + 1`) from `PlayerStatus` so the
/// standalone CLI follows gapless/crossfade transitions without looping Track 2 forever.
fn detect_seamless_advance(
    idx: &mut usize,
    last_transition_seq: &mut Option<u64>,
    tracks: &[Track],
    st: &lyra_core::PlayerStatus,
) -> bool {
    if !matches!(st.state, PlayerState::Playing | PlayerState::Paused) {
        return false;
    }
    let seq_advanced = match *last_transition_seq {
        None => {
            *last_transition_seq = Some(st.transition_seq);
            false
        }
        Some(prev) => st.transition_seq > prev,
    };
    let Some(next) = tracks.get(*idx + 1) else {
        return false;
    };
    let id_moved_to_next =
        st.track_id.as_deref() == Some(next.id.as_str()) && tracks[*idx].id != next.id;
    if id_moved_to_next || (seq_advanced && st.track_id.as_deref() == Some(next.id.as_str())) {
        *idx += 1;
        *last_transition_seq = Some(st.transition_seq);
        return true;
    }
    false
}

fn play_non_tty_loop(
    pb: &Arc<dyn Playback>,
    tracks: &[Track],
    pref: lyra_core::PlaybackPref,
    initial_quality: StreamQuality,
) -> Result<String, String> {
    let mut idx = 0usize;
    let mut quality = initial_quality;
    let mut last_transition_seq: Option<u64> = None;
    loop {
        let track = &tracks[idx];
        let _ = writeln!(
            io::stdout().lock(),
            "▶ [{}/{}] {} — {} ({})",
            idx + 1,
            tracks.len(),
            sanitize_terminal(&track.title),
            sanitize_terminal(&track.artist),
            sanitize_terminal(&quality.label())
        );
        let mut seamless = false;
        loop {
            std::thread::sleep(Duration::from_millis(200));
            let st = pb.status().map_err(format_core_err)?;
            if let Some(live_q) = &st.quality {
                quality = live_q.clone();
            }
            if detect_seamless_advance(&mut idx, &mut last_transition_seq, tracks, &st) {
                prefetch_upcoming(pb, tracks, idx, pref);
                seamless = true;
                break;
            }
            match st.state {
                PlayerState::Ended => break,
                PlayerState::Error => {
                    return Err(format!("playback failed for `{}`", track.title));
                }
                _ => {}
            }
        }
        if seamless {
            continue;
        }
        if idx + 1 >= tracks.len() {
            let _ = pb.stop();
            return Ok(String::new());
        }
        idx += 1;
        last_transition_seq = None;
        quality = pb.play(&tracks[idx], pref, 0).map_err(format_core_err)?;
        prefetch_upcoming(pb, tracks, idx, pref);
    }
}

fn run_live_player_bar(
    pb: &Arc<dyn Playback>,
    label: &str,
    tracks: &[Track],
    pref: lyra_core::PlaybackPref,
    volume: &mut u8,
    initial_quality: StreamQuality,
) -> Result<(), String> {
    let _guard = TerminalGuard::enter_raw(false)
        .map_err(|e| format!("failed to enter raw terminal mode: {e}"))?;
    let mut reader = KeyReader::new();
    let mut idx = 0usize;
    let mut quality = initial_quality;
    let mut paused = false;
    let mut last_transition_seq: Option<u64> = None;
    let mut last_draw = Instant::now() - Duration::from_secs(1);

    // Reserve 3 lines for the inline player status block.
    {
        let mut out = io::stdout().lock();
        let _ = write!(out, "\n\n\n\x1b[3A");
        let _ = out.flush();
    }

    let result = loop {
        if termination_signal().is_some() {
            break Ok(());
        }
        let status = pb.status().unwrap_or_default();
        if let Some(live_q) = &status.quality {
            quality = live_q.clone();
        }
        if detect_seamless_advance(&mut idx, &mut last_transition_seq, tracks, &status) {
            paused = status.state == PlayerState::Paused;
            prefetch_upcoming(pb, tracks, idx, pref);
            last_draw = Instant::now() - Duration::from_secs(1);
        }
        if status.state == PlayerState::Ended {
            if idx + 1 < tracks.len() {
                idx += 1;
                last_transition_seq = None;
                match pb.play(&tracks[idx], pref, 0) {
                    Ok(q) => {
                        quality = q;
                        paused = false;
                        prefetch_upcoming(pb, tracks, idx, pref);
                    }
                    Err(e) => break Err(format_core_err(e)),
                }
                continue;
            }
            break Ok(());
        }
        if status.state == PlayerState::Error {
            break Err(format!("playback error on `{}`", tracks[idx].title));
        }

        let state_str = match status.state {
            PlayerState::Playing => "Playing",
            PlayerState::Paused => "Paused",
            PlayerState::Loading => "Loading",
            _ if paused => "Paused",
            _ => "Stopped",
        };
        let pos_ms = status.position.as_millis() as u64;
        let dur_ms = if status.duration.is_zero() {
            tracks[idx].duration_ms
        } else {
            status.duration.as_millis() as u64
        };

        if last_draw.elapsed() >= Duration::from_millis(80) {
            draw_inline_bar(
                label,
                &tracks[idx],
                idx,
                tracks.len(),
                state_str,
                pos_ms,
                dur_ms,
                &quality.label(),
                *volume,
            );
            last_draw = Instant::now();
        }

        match reader.read_timeout(Duration::from_millis(80)) {
            Ok(Some(key)) => {
                last_draw = Instant::now() - Duration::from_secs(1);
                match key {
                    Key::Char('q') | Key::CtrlC => break Ok(()),
                    Key::Char(' ') => {
                        if paused || status.state == PlayerState::Paused {
                            let _ = pb.resume();
                            paused = false;
                        } else {
                            let _ = pb.pause();
                            paused = true;
                        }
                    }
                    Key::Char('n') => {
                        if idx + 1 < tracks.len() {
                            idx += 1;
                            last_transition_seq = None;
                            if let Ok(q) = pb.play(&tracks[idx], pref, 0) {
                                quality = q;
                                paused = false;
                                prefetch_upcoming(pb, tracks, idx, pref);
                            }
                        }
                    }
                    Key::Char('p') => {
                        if pos_ms > 3_500 || idx == 0 {
                            let _ = pb.seek(0);
                        } else {
                            idx -= 1;
                            last_transition_seq = None;
                            if let Ok(q) = pb.play(&tracks[idx], pref, 0) {
                                quality = q;
                                paused = false;
                                prefetch_upcoming(pb, tracks, idx, pref);
                            }
                        }
                    }
                    Key::Right => {
                        let next_pos = pos_ms.saturating_add(10_000).min(dur_ms.max(pos_ms));
                        let _ = pb.seek(next_pos);
                    }
                    Key::Left => {
                        let prev_pos = pos_ms.saturating_sub(10_000);
                        let _ = pb.seek(prev_pos);
                    }
                    Key::Char('+') | Key::Char('=') => {
                        *volume = (*volume).saturating_add(5).min(100);
                        let _ = pb.set_volume(*volume);
                    }
                    Key::Char('-') => {
                        *volume = (*volume).saturating_sub(5);
                        let _ = pb.set_volume(*volume);
                    }
                    _ => {}
                }
            }
            Ok(None) => {
                if termination_signal().is_some() {
                    break Ok(());
                }
            }
            Err(e) => break Err(format!("terminal input error: {e}")),
        }
    };

    let _ = pb.stop();
    {
        let mut out = io::stdout().lock();
        let _ = write!(out, "\n\n\n");
        let _ = out.flush();
    }
    result
}

#[allow(clippy::too_many_arguments)]
fn draw_inline_bar(
    label: &str,
    track: &Track,
    idx: usize,
    total: usize,
    state: &str,
    pos_ms: u64,
    dur_ms: u64,
    quality_label: &str,
    volume: u8,
) {
    let (cols, _) = terminal_size();
    let max_w = cols.max(40);
    let icon = state_icon(state);

    let title = sanitize_terminal(&track.title);
    let artist = sanitize_terminal(&track.artist);
    let album = sanitize_terminal(&track.album);
    let label = sanitize_terminal(label);
    let quality_label = sanitize_terminal(quality_label);
    let line1 = if total > 1 {
        format!(
            "{icon} [{}/{}] {title} — {artist}  ({label})",
            idx + 1,
            total
        )
    } else {
        format!("{icon} {title} — {artist} · {album}")
    };
    let time = format!(
        "{} / {}",
        format_duration_ms(pos_ms),
        format_duration_ms(dur_ms)
    );
    let suffix = if quality_label.is_empty() {
        format!(" {time}  Vol {volume}%")
    } else {
        format!(" {time}  [{quality_label}]  Vol {volume}%")
    };
    let bar_w = max_w
        .saturating_sub(suffix.chars().count() + 4)
        .clamp(10, 36);
    let bar = format_progress_bar(pos_ms, dur_ms, bar_w);
    let line2 = format!("  {bar}{suffix}");
    let line3 = "  [Space] Play/Pause  [n/p] Next/Prev  [←/→] Seek  [+/-] Vol  [q] Quit";

    let mut out = io::stdout().lock();
    let _ = write!(
        out,
        "\r\x1b[2K\x1b[1m{}\x1b[0m\n\r\x1b[2K{}\n\r\x1b[2K\x1b[2m{}\x1b[0m\x1b[2A\r",
        truncate_text(&line1, max_w),
        truncate_text(&line2, max_w),
        truncate_text(line3, max_w),
    );
    let _ = out.flush();
}

pub fn format_core_err(err: CoreError) -> String {
    match err {
        CoreError::Unauthorized => {
            "not signed in to Apple Music (sign in via the Lyra desktop app, or pass `--mock`)"
                .to_string()
        }
        other => other.to_string(),
    }
}

fn to_pretty_json<T: Serialize>(value: &T) -> Result<String, String> {
    let text = serde_json::to_string_pretty(value).map_err(|e| e.to_string())?;
    Ok(format!("{text}\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mock_search_supports_filters_limits_and_json() {
        let runner = Standalone::new_mock();

        let human = runner
            .run_catalog_command(
                &Command::Search {
                    query: "Neon".into(),
                    kind: SearchType::All,
                    limit: 5,
                },
                false,
            )
            .expect("human search");
        assert!(human.contains("Midnight Arcade"));
        assert!(human.contains("Neon Tides"));

        let json = runner
            .run_catalog_command(
                &Command::Search {
                    query: "Neon".into(),
                    kind: SearchType::Albums,
                    limit: 1,
                },
                true,
            )
            .expect("json album search");
        let parsed: serde_json::Value = serde_json::from_str(&json).expect("valid search json");
        assert_eq!(parsed["query"], "Neon");
        assert_eq!(parsed["songs"].as_array().unwrap().len(), 0);
        assert_eq!(parsed["albums"].as_array().unwrap().len(), 1);
        assert_eq!(parsed["albums"][0]["id"], "album-0");
        assert_eq!(parsed["artists"].as_array().unwrap().len(), 0);
        assert_eq!(parsed["playlists"].as_array().unwrap().len(), 0);
    }

    #[test]
    fn mock_library_categories_return_valid_json_and_human_output() {
        let runner = Standalone::new_mock();
        for cat in [
            LibraryCategory::Songs,
            LibraryCategory::Albums,
            LibraryCategory::Artists,
            LibraryCategory::Playlists,
            LibraryCategory::Favorites,
        ] {
            let cmd = Command::Library { category: cat };
            let human = runner.run_catalog_command(&cmd, false).unwrap();
            assert!(!human.is_empty());

            let json = runner.run_catalog_command(&cmd, true).unwrap();
            let parsed: serde_json::Value =
                serde_json::from_str(&json).expect("valid library json");
            assert!(parsed.is_array(), "expected array for {cat:?}");
            if cat != LibraryCategory::Favorites {
                assert!(
                    !parsed.as_array().unwrap().is_empty(),
                    "expected non-empty mock library for {cat:?}"
                );
            }
        }
    }

    #[test]
    fn mock_album_playlist_artist_and_lyrics_json_and_human() {
        let runner = Standalone::new_mock();

        let album_json = runner
            .run_catalog_command(
                &Command::Album {
                    id: "album-0".into(),
                },
                true,
            )
            .unwrap();
        let album: Album = serde_json::from_str(&album_json).unwrap();
        assert_eq!(album.title, "Midnight Arcade");
        assert_eq!(album.tracks.len(), 10);

        let pl_json = runner
            .run_catalog_command(&Command::Playlist { id: "pl-0".into() }, true)
            .unwrap();
        let pl: Playlist = serde_json::from_str(&pl_json).unwrap();
        assert_eq!(pl.title, "Midnight Sessions");
        assert!(!pl.tracks.is_empty());

        let artist_json = runner
            .run_catalog_command(
                &Command::Artist {
                    id: "artist-0".into(),
                },
                true,
            )
            .unwrap();
        let artist: Artist = serde_json::from_str(&artist_json).unwrap();
        assert_eq!(artist.name, "Neon Tides");
        assert!(!artist.top_songs.is_empty());

        let lyrics_human = runner
            .run_catalog_command(
                &Command::Lyrics {
                    track_id: "170000000000".into(),
                },
                false,
            )
            .unwrap();
        assert!(lyrics_human.contains("[0:00] City lights in the rearview"));

        let lyrics_json = runner
            .run_catalog_command(
                &Command::Lyrics {
                    track_id: "170000000000".into(),
                },
                true,
            )
            .unwrap();
        let lyrics: lyra_core::Lyrics = serde_json::from_str(&lyrics_json).unwrap();
        assert!(lyrics.synced);
        assert!(!lyrics.lines.is_empty());
    }

    #[test]
    fn resolves_track_album_playlist_and_rejects_missing_or_unavailable() {
        let runner = Standalone::new_mock();
        let cat = runner.catalog();

        let (_, single) = resolve_play_target(cat.as_ref(), "170000000000").unwrap();
        assert_eq!(single.len(), 1);
        assert_eq!(single[0].id, "170000000000");

        let (label, album_tracks) = resolve_play_target(cat.as_ref(), "album-0").unwrap();
        assert!(label.contains("Midnight Arcade"));
        // album-0 has 10 tracks, 2 of which are unavailable/unreleased in MockCatalog.
        assert_eq!(album_tracks.len(), 8);
        assert!(album_tracks.iter().all(Track::playable));

        let (pl_label, pl_tracks) = resolve_play_target(cat.as_ref(), "pl-0").unwrap();
        assert_eq!(pl_label, "Midnight Sessions");
        assert!(!pl_tracks.is_empty());

        // Track 2 of album-0 is Availability::Unavailable in MockCatalog.
        assert!(resolve_play_target(cat.as_ref(), "170000000002").is_err());
        assert!(resolve_play_target(cat.as_ref(), "nonexistent-id").is_err());
    }

    #[test]
    fn mock_play_target_outputs_json_or_human_when_non_tty() {
        let mut runner = Standalone::new_mock();
        let json = runner.play_target("album-0", true).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&json).expect("valid play json");
        assert_eq!(parsed["queue_len"], 8);
        assert_eq!(parsed["track"]["id"], "170000000000");
        assert_eq!(parsed["quality"], "24-bit/48 kHz ALAC");

        let human = runner.play_target("170000000000", false).unwrap();
        assert!(human.contains("Playing"));
        assert!(human.contains("170000000000"));
    }

    #[test]
    fn standalone_seamless_advance_tracks_queue_without_looping_track_two() {
        let mk = |id: &str| Track {
            id: id.into(),
            title: format!("Track {id}"),
            artist: "Artist".into(),
            duration_ms: 180_000,
            ..Default::default()
        };
        let tracks = vec![mk("a"), mk("b"), mk("c")];
        let mut idx = 0usize;
        let mut seq_base: Option<u64> = None;

        // First poll with non-zero session counter establishes baseline without advancing.
        let base_a = lyra_core::PlayerStatus {
            state: PlayerState::Playing,
            track_id: Some("a".into()),
            transition_seq: 5,
            ..Default::default()
        };
        assert!(!detect_seamless_advance(
            &mut idx,
            &mut seq_base,
            &tracks,
            &base_a
        ));
        assert_eq!(idx, 0);
        assert_eq!(seq_base, Some(5));

        // Seamless engine transition A -> B advances idx to 1.
        let to_b = lyra_core::PlayerStatus {
            state: PlayerState::Playing,
            track_id: Some("b".into()),
            transition_seq: 6,
            ..Default::default()
        };
        assert!(detect_seamless_advance(
            &mut idx,
            &mut seq_base,
            &tracks,
            &to_b
        ));
        assert_eq!(idx, 1);

        // Subsequent polls on B do not advance again.
        assert!(!detect_seamless_advance(
            &mut idx,
            &mut seq_base,
            &tracks,
            &to_b
        ));
        assert_eq!(idx, 1);

        // Seamless transition B -> C advances idx to 2.
        let to_c = lyra_core::PlayerStatus {
            state: PlayerState::Playing,
            track_id: Some("c".into()),
            transition_seq: 7,
            ..Default::default()
        };
        assert!(detect_seamless_advance(
            &mut idx,
            &mut seq_base,
            &tracks,
            &to_c
        ));
        assert_eq!(idx, 2);
    }
}
