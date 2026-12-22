//! Linux MPRIS2 D-Bus service backed by `zbus::blocking`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use lyra_core::{PlayerStatus, Track};
use zbus::blocking::Connection;
use zbus::object_server::SignalEmitter;
use zbus::zvariant::{ObjectPath, OwnedValue, Value};

use crate::state::{MetadataSnapshot, PlayerSnapshot, UpdateDiff};
use crate::{BUS_NAME, Command, MprisError, OBJECT_PATH, RepeatMode, validate_play_tracks};

const PROPERTIES_INTERFACE: &str = "org.freedesktop.DBus.Properties";
const PLAYER_INTERFACE: &str = "org.mpris.MediaPlayer2.Player";

type CommandHandler = Arc<dyn Fn(Command) + Send + Sync>;

fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn insert_val<'a>(map: &mut HashMap<String, OwnedValue>, key: &str, value: impl Into<Value<'a>>) {
    if let Ok(owned) = OwnedValue::try_from(value.into()) {
        map.insert(key.to_string(), owned);
    }
}

fn metadata_to_dbus_map(meta: &MetadataSnapshot) -> HashMap<String, OwnedValue> {
    let mut map: HashMap<String, OwnedValue> = HashMap::with_capacity(9);
    if let Some(track_id) = &meta.track_id
        && let Ok(path) = ObjectPath::try_from(track_id.as_str())
    {
        insert_val(&mut map, "mpris:trackid", path);
    }
    if let Some(length_us) = meta.length_us {
        map.insert("mpris:length".to_string(), OwnedValue::from(length_us));
    }
    if let Some(art_url) = &meta.art_url {
        insert_val(&mut map, "mpris:artUrl", art_url.as_str());
    }
    if let Some(title) = &meta.title {
        insert_val(&mut map, "xesam:title", title.as_str());
    }
    if let Some(artist) = &meta.artist {
        insert_val(&mut map, "xesam:artist", [artist.as_str()].as_slice());
    }
    if let Some(album) = &meta.album {
        insert_val(&mut map, "xesam:album", album.as_str());
    }
    if let Some(track_number) = meta.track_number {
        map.insert(
            "xesam:trackNumber".to_string(),
            OwnedValue::from(track_number),
        );
    }
    if let Some(disc_number) = meta.disc_number {
        map.insert(
            "xesam:discNumber".to_string(),
            OwnedValue::from(disc_number),
        );
    }
    if let Some(lossless_label) = &meta.lossless_label {
        insert_val(
            &mut map,
            "xesam:comment",
            [lossless_label.as_str()].as_slice(),
        );
    }
    map
}

// ── org.mpris.MediaPlayer2 ───────────────────────────────────────────────────

struct MediaPlayer2 {
    on_command: CommandHandler,
}

#[zbus::interface(name = "org.mpris.MediaPlayer2")]
impl MediaPlayer2 {
    fn raise(&self) {
        (self.on_command)(Command::Raise);
    }
    fn quit(&self) {
        (self.on_command)(Command::Quit);
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn can_quit(&self) -> bool {
        true
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn can_raise(&self) -> bool {
        true
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn has_track_list(&self) -> bool {
        false
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn identity(&self) -> &'static str {
        "Lyra"
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn desktop_entry(&self) -> &'static str {
        lyra_core::DESKTOP_ID
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn supported_uri_schemes(&self) -> Vec<String> {
        Vec::new()
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn supported_mime_types(&self) -> Vec<String> {
        Vec::new()
    }
}

// ── org.mpris.MediaPlayer2.Player ────────────────────────────────────────────

struct MediaPlayer2Player {
    state: Arc<Mutex<PlayerSnapshot>>,
    emit_lock: Arc<Mutex<()>>,
    on_command: CommandHandler,
}

#[zbus::interface(name = "org.mpris.MediaPlayer2.Player")]
impl MediaPlayer2Player {
    fn next(&self) {
        (self.on_command)(Command::Next);
    }
    fn previous(&self) {
        (self.on_command)(Command::Previous);
    }
    fn pause(&self) {
        (self.on_command)(Command::Pause);
    }
    fn play_pause(&self) {
        (self.on_command)(Command::PlayPause);
    }
    fn stop(&self) {
        (self.on_command)(Command::Stop);
    }
    fn play(&self) {
        (self.on_command)(Command::Play);
    }

    fn seek(&self, offset: i64) {
        {
            // Hold the extrapolated target so a stale status tick cannot emit Seeked backwards.
            let _emit = lock_unpoisoned(&self.emit_lock);
            let mut state = lock_unpoisoned(&self.state);
            let now = Instant::now();
            let target = state
                .live_position_us(now)
                .max(0)
                .saturating_add(offset)
                .max(0) as u64;
            state.hold_position(Duration::from_micros(target), now);
        }
        (self.on_command)(Command::Seek(offset));
    }

    fn set_position(&self, track_id: ObjectPath<'_>, position: i64) {
        let valid_pos = {
            let _emit = lock_unpoisoned(&self.emit_lock);
            let mut state = lock_unpoisoned(&self.state);
            let valid = state.validate_set_position(track_id.as_str(), position);
            if let Some(pos) = valid {
                state.hold_position(pos, Instant::now());
            }
            valid
        };
        if let Some(pos) = valid_pos {
            (self.on_command)(Command::SetPosition(pos));
        }
    }

    fn open_uri(&self, _uri: &str) {}

    #[zbus(signal)]
    async fn seeked(emitter: &SignalEmitter<'_>, position: i64) -> zbus::Result<()>;

    #[zbus(property)]
    fn playback_status(&self) -> &'static str {
        lock_unpoisoned(&self.state).playback_status.as_str()
    }

    #[zbus(property)]
    fn rate(&self) -> f64 {
        1.0
    }

    #[zbus(property)]
    fn set_rate(&self, _rate: f64) {}

    #[zbus(property(emits_changed_signal = "const"))]
    fn minimum_rate(&self) -> f64 {
        1.0
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn maximum_rate(&self) -> f64 {
        1.0
    }

    #[zbus(property)]
    fn metadata(&self) -> HashMap<String, OwnedValue> {
        let meta = Arc::clone(&lock_unpoisoned(&self.state).metadata);
        metadata_to_dbus_map(&meta)
    }

    #[zbus(property)]
    fn volume(&self) -> f64 {
        lock_unpoisoned(&self.state).volume
    }

    #[zbus(property)]
    fn set_volume(&self, value: f64) -> zbus::fdo::Result<()> {
        if !value.is_finite() {
            return Err(zbus::fdo::Error::InvalidArgs(
                "volume must be finite".into(),
            ));
        }
        let clamped = value.clamp(0.0, 1.0);
        {
            let _emit = lock_unpoisoned(&self.emit_lock);
            lock_unpoisoned(&self.state).hold_volume(clamped, Instant::now());
        }
        (self.on_command)(Command::SetVolume(clamped));
        Ok(())
    }

    #[zbus(property(emits_changed_signal = "false"))]
    fn position(&self) -> i64 {
        lock_unpoisoned(&self.state).live_position_us(Instant::now())
    }

    #[zbus(property)]
    fn can_go_next(&self) -> bool {
        lock_unpoisoned(&self.state).can_go_next
    }

    #[zbus(property)]
    fn can_go_previous(&self) -> bool {
        lock_unpoisoned(&self.state).can_go_previous
    }

    #[zbus(property)]
    fn can_play(&self) -> bool {
        lock_unpoisoned(&self.state).can_play
    }

    #[zbus(property)]
    fn can_pause(&self) -> bool {
        lock_unpoisoned(&self.state).can_pause
    }

    #[zbus(property)]
    fn can_seek(&self) -> bool {
        lock_unpoisoned(&self.state).can_seek
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn can_control(&self) -> bool {
        true
    }
}

// ── org.lyra.Control ─────────────────────────────────────────────────────────

struct LyraControl {
    state: Arc<Mutex<PlayerSnapshot>>,
    emit_lock: Arc<Mutex<()>>,
    on_command: CommandHandler,
}

#[zbus::interface(name = "org.lyra.Control")]
impl LyraControl {
    fn status_json(&self) -> String {
        let status = lock_unpoisoned(&self.state).control_status(Instant::now());
        serde_json::to_string(&status).unwrap_or_else(|_| "{}".to_string())
    }

    fn queue_json(&self) -> String {
        let queue = lock_unpoisoned(&self.state).control_queue();
        serde_json::to_string(&queue).unwrap_or_else(|_| "[]".to_string())
    }

    fn play_track(&self, track_id: &str) -> zbus::fdo::Result<()> {
        let id = track_id.trim();
        if id.is_empty() {
            return Err(zbus::fdo::Error::InvalidArgs(
                "track_id must not be empty".into(),
            ));
        }
        (self.on_command)(Command::PlayTrack(id.to_string()));
        Ok(())
    }

    fn play_tracks(&self, track_ids: Vec<String>, start: u32) -> zbus::fdo::Result<()> {
        let (ids, start_idx) = validate_play_tracks(&track_ids, start)
            .map_err(|msg| zbus::fdo::Error::InvalidArgs(msg.into()))?;
        (self.on_command)(Command::PlayTracks {
            track_ids: ids,
            start: start_idx,
        });
        Ok(())
    }

    fn set_volume(&self, volume: f64) -> zbus::fdo::Result<()> {
        if !volume.is_finite() {
            return Err(zbus::fdo::Error::InvalidArgs(
                "volume must be finite".into(),
            ));
        }
        let clamped = volume.clamp(0.0, 1.0);
        {
            let _emit = lock_unpoisoned(&self.emit_lock);
            lock_unpoisoned(&self.state).hold_volume(clamped, Instant::now());
        }
        (self.on_command)(Command::SetVolume(clamped));
        Ok(())
    }
}

// ── Handle ───────────────────────────────────────────────────────────────────

struct Inner {
    conn: Connection,
    state: Arc<Mutex<PlayerSnapshot>>,
    emit_lock: Arc<Mutex<()>>,
    warned_emit_err: AtomicBool,
}

impl std::fmt::Debug for Inner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Mpris")
            .field("bus_name", &BUS_NAME)
            .finish()
    }
}

#[derive(Clone, Debug)]
pub(crate) struct PlatformMpris {
    inner: Arc<Inner>,
}

fn bus_err(e: zbus::Error) -> MprisError {
    MprisError::Bus(e.to_string())
}

impl PlatformMpris {
    pub(crate) fn start(
        on_command: impl Fn(Command) + Send + Sync + 'static,
    ) -> Result<Self, MprisError> {
        let on_command: CommandHandler = Arc::new(on_command);
        let state = Arc::new(Mutex::new(PlayerSnapshot::default()));
        let emit_lock = Arc::new(Mutex::new(()));

        let root_iface = MediaPlayer2 {
            on_command: Arc::clone(&on_command),
        };
        let player_iface = MediaPlayer2Player {
            state: Arc::clone(&state),
            emit_lock: Arc::clone(&emit_lock),
            on_command: Arc::clone(&on_command),
        };
        let control_iface = LyraControl {
            state: Arc::clone(&state),
            emit_lock: Arc::clone(&emit_lock),
            on_command,
        };

        let conn = zbus::blocking::connection::Builder::session()
            .map_err(bus_err)?
            .name(BUS_NAME)
            .map_err(bus_err)?
            .serve_at(OBJECT_PATH, root_iface)
            .map_err(bus_err)?
            .serve_at(OBJECT_PATH, player_iface)
            .map_err(bus_err)?
            .serve_at(OBJECT_PATH, control_iface)
            .map_err(bus_err)?
            .build()
            .map_err(bus_err)?;

        log::debug!("MPRIS2 service registered on session bus as {BUS_NAME}");
        Ok(Self {
            inner: Arc::new(Inner {
                conn,
                state,
                emit_lock,
                warned_emit_err: AtomicBool::new(false),
            }),
        })
    }

    pub(crate) fn update(
        &self,
        track: Option<&Track>,
        status: &PlayerStatus,
        volume: f64,
        can_next: bool,
        can_prev: bool,
    ) {
        let _emit_guard = lock_unpoisoned(&self.inner.emit_lock);
        let diff = {
            let mut state = lock_unpoisoned(&self.inner.state);
            state.apply_update(track, status, volume, can_next, can_prev, Instant::now())
        };
        if diff.has_property_changes() || diff.seeked_us.is_some() {
            self.emit_diff(&diff);
        }
    }

    pub(crate) fn update_control(
        &self,
        shuffle: bool,
        repeat: RepeatMode,
        current: Option<&Track>,
        upcoming: &[&Track],
    ) {
        let mut state = lock_unpoisoned(&self.inner.state);
        state.apply_control(shuffle, repeat, current, upcoming);
    }

    fn emit_diff(&self, diff: &UpdateDiff) {
        if diff.has_property_changes() {
            let mut changed: HashMap<&'static str, OwnedValue> = HashMap::with_capacity(8);
            if let Some(status) = diff.playback_status
                && let Ok(val) = OwnedValue::try_from(Value::from(status.as_str()))
            {
                changed.insert("PlaybackStatus", val);
            }
            if let Some(meta) = &diff.metadata
                && let Ok(val) = OwnedValue::try_from(Value::from(metadata_to_dbus_map(meta)))
            {
                changed.insert("Metadata", val);
            }
            if let Some(volume) = diff.volume {
                changed.insert("Volume", OwnedValue::from(volume));
            }
            for (name, val) in [
                ("CanGoNext", diff.can_go_next),
                ("CanGoPrevious", diff.can_go_previous),
                ("CanPlay", diff.can_play),
                ("CanPause", diff.can_pause),
                ("CanSeek", diff.can_seek),
            ] {
                if let Some(v) = val {
                    changed.insert(name, OwnedValue::from(v));
                }
            }
            if !changed.is_empty() {
                let invalidated: &[&str] = &[];
                if let Err(err) = self.inner.conn.emit_signal(
                    None::<&str>,
                    OBJECT_PATH,
                    PROPERTIES_INTERFACE,
                    "PropertiesChanged",
                    &(PLAYER_INTERFACE, changed, invalidated),
                ) {
                    self.warn_emit_once(&err);
                }
            }
        }

        if let Some(pos_us) = diff.seeked_us
            && let Err(err) = self.inner.conn.emit_signal(
                None::<&str>,
                OBJECT_PATH,
                PLAYER_INTERFACE,
                "Seeked",
                &(pos_us,),
            )
        {
            self.warn_emit_once(&err);
        }
    }

    fn warn_emit_once(&self, err: &zbus::Error) {
        if !self.inner.warned_emit_err.swap(true, Ordering::Relaxed) {
            log::warn!("MPRIS2 signal emission failed: {err}");
        }
    }
}
