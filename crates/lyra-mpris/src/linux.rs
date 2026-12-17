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
use crate::{BUS_NAME, Command, MprisError, OBJECT_PATH};

const PROPERTIES_INTERFACE: &str = "org.freedesktop.DBus.Properties";
const PLAYER_INTERFACE: &str = "org.mpris.MediaPlayer2.Player";

type CommandHandler = Arc<dyn Fn(Command) + Send + Sync>;

fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|err| err.into_inner())
}

fn metadata_to_dbus_map(meta: &MetadataSnapshot) -> HashMap<String, OwnedValue> {
    let mut map: HashMap<String, OwnedValue> = HashMap::with_capacity(9);

    if let Some(track_id) = &meta.track_id
        && let Ok(path) = ObjectPath::try_from(track_id.as_str())
        && let Ok(val) = OwnedValue::try_from(Value::from(path))
    {
        map.insert("mpris:trackid".to_string(), val);
    }
    if let Some(length_us) = meta.length_us {
        map.insert("mpris:length".to_string(), OwnedValue::from(length_us));
    }
    if let Some(art_url) = &meta.art_url
        && let Ok(val) = OwnedValue::try_from(Value::from(art_url.as_str()))
    {
        map.insert("mpris:artUrl".to_string(), val);
    }
    if let Some(title) = &meta.title
        && let Ok(val) = OwnedValue::try_from(Value::from(title.as_str()))
    {
        map.insert("xesam:title".to_string(), val);
    }
    if let Some(artist) = &meta.artist
        && let Ok(val) = OwnedValue::try_from(Value::from(vec![artist.as_str()]))
    {
        map.insert("xesam:artist".to_string(), val);
    }
    if let Some(album) = &meta.album
        && let Ok(val) = OwnedValue::try_from(Value::from(album.as_str()))
    {
        map.insert("xesam:album".to_string(), val);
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
    if let Some(lossless_label) = &meta.lossless_label
        && let Ok(val) = OwnedValue::try_from(Value::from(vec![lossless_label.as_str()]))
    {
        map.insert("xesam:comment".to_string(), val);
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
            // Hold the extrapolated target so a status tick still at the old
            // playhead cannot emit Seeked backwards. Drop the lock before the
            // callback: it may call update(), which takes the same lock.
            let _emit = lock_unpoisoned(&self.emit_lock);
            let mut state = lock_unpoisoned(&self.state);
            let now = Instant::now();
            let live = state.live_position_us(now).max(0);
            let target = live.saturating_add(offset).max(0) as u64;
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
        let state = lock_unpoisoned(&self.state);
        metadata_to_dbus_map(&state.metadata)
    }

    #[zbus(property)]
    fn volume(&self) -> f64 {
        lock_unpoisoned(&self.state).volume
    }

    #[zbus(property)]
    fn set_volume(&self, value: f64) -> zbus::fdo::Result<()> {
        if !value.is_finite() {
            return Err(zbus::fdo::Error::InvalidArgs(
                "volume must be finite".to_string(),
            ));
        }
        let clamped = value.clamp(0.0, 1.0);
        {
            let _emit = lock_unpoisoned(&self.emit_lock);
            let mut state = lock_unpoisoned(&self.state);
            state.hold_volume(clamped, Instant::now());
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
            on_command,
        };

        let conn = zbus::blocking::connection::Builder::session()
            .map_err(|e| MprisError::Bus(e.to_string()))?
            .name(BUS_NAME)
            .map_err(|e| MprisError::Bus(e.to_string()))?
            .serve_at(OBJECT_PATH, root_iface)
            .map_err(|e| MprisError::Bus(e.to_string()))?
            .serve_at(OBJECT_PATH, player_iface)
            .map_err(|e| MprisError::Bus(e.to_string()))?
            .build()
            .map_err(|e| MprisError::Bus(e.to_string()))?;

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

        self.emit_diff(&diff);
    }

    fn emit_diff(&self, diff: &UpdateDiff) {
        if diff.has_property_changes() {
            let mut changed: HashMap<&'static str, OwnedValue> = HashMap::with_capacity(8);

            if let Some(status) = diff.playback_status
                && let Ok(val) = OwnedValue::try_from(Value::from(status.as_str()))
            {
                changed.insert("PlaybackStatus", val);
            }
            if let Some(meta) = &diff.metadata {
                let map = metadata_to_dbus_map(meta);
                if let Ok(val) = OwnedValue::try_from(Value::from(map)) {
                    changed.insert("Metadata", val);
                }
            }
            if let Some(volume) = diff.volume {
                changed.insert("Volume", OwnedValue::from(volume));
            }
            if let Some(v) = diff.can_go_next {
                changed.insert("CanGoNext", OwnedValue::from(v));
            }
            if let Some(v) = diff.can_go_previous {
                changed.insert("CanGoPrevious", OwnedValue::from(v));
            }
            if let Some(v) = diff.can_play {
                changed.insert("CanPlay", OwnedValue::from(v));
            }
            if let Some(v) = diff.can_pause {
                changed.insert("CanPause", OwnedValue::from(v));
            }
            if let Some(v) = diff.can_seek {
                changed.insert("CanSeek", OwnedValue::from(v));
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
