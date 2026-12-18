//! Remote D-Bus client for controlling a running Lyra GUI instance.
//!
//! Uses standard MPRIS2 (`org.mpris.MediaPlayer2.Player`) and the extended `org.lyra.Control`
//! interface on `org.mpris.MediaPlayer2.lyra` (`/org/mpris/MediaPlayer2`). Falls back cleanly
//! to standard MPRIS2 properties if `org.lyra.Control` is not exposed.

use crate::cli::Command;
use crate::format::{format_queue_human, format_status_human};
use lyra_mpris::{ControlStatus, QueueEntry};

#[cfg(target_os = "linux")]
mod platform {
    use std::collections::HashMap;

    use lyra_mpris::{
        BUS_NAME, CONTROL_INTERFACE, ControlStatus, OBJECT_PATH, QualitySnapshot, QueueEntry,
        RepeatMode,
    };
    use zbus::blocking::{Connection, Proxy};
    use zbus::proxy::CacheProperties;
    use zbus::zvariant::{OwnedObjectPath, OwnedValue};

    use crate::cli::{SeekTarget, VolumeTarget};

    const PLAYER_INTERFACE: &str = "org.mpris.MediaPlayer2.Player";

    pub fn is_gui_running() -> bool {
        let Ok(conn) = Connection::session() else {
            return false;
        };
        name_has_owner(&conn, BUS_NAME).unwrap_or(false)
    }

    fn name_has_owner(conn: &Connection, name: &str) -> Result<bool, String> {
        let dbus = Proxy::new(
            conn,
            "org.freedesktop.DBus",
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
        )
        .map_err(|e| format!("failed to contact session D-Bus: {e}"))?;
        dbus.call("NameHasOwner", &(name,))
            .map_err(|e| format!("D-Bus NameHasOwner failed: {e}"))
    }

    #[derive(Clone)]
    pub struct RemoteClient {
        conn: Connection,
    }

    impl RemoteClient {
        pub fn connect() -> Result<Self, String> {
            let conn = Connection::session()
                .map_err(|e| format!("cannot connect to session D-Bus: {e}"))?;
            if !name_has_owner(&conn, BUS_NAME)? {
                return Err(format!(
                    "Lyra is not running on the session D-Bus ({BUS_NAME}). \
                     Start Lyra or use `--standalone` / `--mock`."
                ));
            }
            Ok(Self { conn })
        }

        fn player_proxy(&self) -> Result<Proxy<'_>, String> {
            zbus::blocking::proxy::Builder::<Proxy<'_>>::new(&self.conn)
                .destination(BUS_NAME)
                .map_err(|e| e.to_string())?
                .path(OBJECT_PATH)
                .map_err(|e| e.to_string())?
                .interface(PLAYER_INTERFACE)
                .map_err(|e| e.to_string())?
                .cache_properties(CacheProperties::No)
                .build()
                .map_err(|e| format!("failed to build MPRIS Player proxy: {e}"))
        }

        fn control_proxy(&self) -> Result<Proxy<'_>, String> {
            zbus::blocking::proxy::Builder::<Proxy<'_>>::new(&self.conn)
                .destination(BUS_NAME)
                .map_err(|e| e.to_string())?
                .path(OBJECT_PATH)
                .map_err(|e| e.to_string())?
                .interface(CONTROL_INTERFACE)
                .map_err(|e| e.to_string())?
                .cache_properties(CacheProperties::No)
                .build()
                .map_err(|e| format!("failed to build {CONTROL_INTERFACE} proxy: {e}"))
        }

        pub fn play(&self) -> Result<(), String> {
            self.player_proxy()?
                .call::<_, _, ()>("Play", &())
                .map_err(|e| format!("MPRIS Play failed: {e}"))
        }

        pub fn play_track(&self, track_id: &str) -> Result<(), String> {
            self.control_proxy()?
                .call::<_, _, ()>("PlayTrack", &(track_id,))
                .map_err(|e| format!("{CONTROL_INTERFACE}.PlayTrack failed: {e}"))
        }

        pub fn pause(&self) -> Result<(), String> {
            self.player_proxy()?
                .call::<_, _, ()>("Pause", &())
                .map_err(|e| format!("MPRIS Pause failed: {e}"))
        }

        pub fn toggle(&self) -> Result<(), String> {
            self.player_proxy()?
                .call::<_, _, ()>("PlayPause", &())
                .map_err(|e| format!("MPRIS PlayPause failed: {e}"))
        }

        pub fn next(&self) -> Result<(), String> {
            self.player_proxy()?
                .call::<_, _, ()>("Next", &())
                .map_err(|e| format!("MPRIS Next failed: {e}"))
        }

        pub fn prev(&self) -> Result<(), String> {
            self.player_proxy()?
                .call::<_, _, ()>("Previous", &())
                .map_err(|e| format!("MPRIS Previous failed: {e}"))
        }

        pub fn stop(&self) -> Result<(), String> {
            self.player_proxy()?
                .call::<_, _, ()>("Stop", &())
                .map_err(|e| format!("MPRIS Stop failed: {e}"))
        }

        pub fn seek(&self, target: SeekTarget) -> Result<(), String> {
            let proxy = self.player_proxy()?;
            match target {
                SeekTarget::RelativeMs(delta_ms) => {
                    let offset_us = delta_ms.saturating_mul(1_000);
                    proxy
                        .call::<_, _, ()>("Seek", &(offset_us,))
                        .map_err(|e| format!("MPRIS Seek failed: {e}"))
                }
                SeekTarget::AbsoluteMs(pos_ms) => {
                    let metadata: HashMap<String, OwnedValue> = proxy
                        .get_property("Metadata")
                        .map_err(|e| format!("failed to read MPRIS Metadata: {e}"))?;
                    let raw_id = metadata
                        .get("mpris:trackid")
                        .ok_or_else(|| "no track is currently playing".to_string())?;
                    let track_path = OwnedObjectPath::try_from(
                        raw_id
                            .try_clone()
                            .map_err(|e| format!("invalid mpris:trackid: {e}"))?,
                    )
                    .map_err(|e| format!("invalid mpris:trackid object path: {e}"))?;
                    let pos_us = i64::try_from(pos_ms.saturating_mul(1_000))
                        .map_err(|_| "seek position out of range".to_string())?;
                    proxy
                        .call::<_, _, ()>("SetPosition", &(&track_path, pos_us))
                        .map_err(|e| format!("MPRIS SetPosition failed: {e}"))
                }
            }
        }

        pub fn volume(&self) -> Result<u8, String> {
            let proxy = self.player_proxy()?;
            let vol: f64 = proxy
                .get_property("Volume")
                .map_err(|e| format!("failed to read MPRIS Volume: {e}"))?;
            Ok((vol.clamp(0.0, 1.0) * 100.0).round() as u8)
        }

        pub fn set_volume(&self, target: VolumeTarget) -> Result<u8, String> {
            match target {
                VolumeTarget::Get => self.volume(),
                VolumeTarget::Set(pct) => {
                    let clamped = pct.min(100);
                    self.write_volume(clamped)?;
                    Ok(clamped)
                }
                VolumeTarget::Delta(delta) => {
                    let current = self.volume()?;
                    let next = (i16::from(current) + delta).clamp(0, 100) as u8;
                    self.write_volume(next)?;
                    Ok(next)
                }
            }
        }

        fn write_volume(&self, pct: u8) -> Result<(), String> {
            let proxy = self.player_proxy()?;
            let val = f64::from(pct.min(100)) / 100.0;
            proxy
                .set_property("Volume", val)
                .map_err(|e| format!("failed to set MPRIS Volume: {e}"))
        }

        pub fn status(&self) -> Result<ControlStatus, String> {
            if let Ok(proxy) = self.control_proxy()
                && let Ok(json) = proxy.call::<_, _, String>("StatusJson", &())
                && let Ok(status) = serde_json::from_str::<ControlStatus>(&json)
            {
                return Ok(status);
            }
            self.status_from_mpris()
        }

        fn status_from_mpris(&self) -> Result<ControlStatus, String> {
            let proxy = self.player_proxy()?;
            let state: String = proxy
                .get_property("PlaybackStatus")
                .map_err(|e| format!("failed to read PlaybackStatus: {e}"))?;
            let volume: f64 = proxy.get_property("Volume").unwrap_or(1.0);
            let pos_us: i64 = proxy.get_property("Position").unwrap_or(0);
            let can_next: bool = proxy.get_property("CanGoNext").unwrap_or(false);
            let can_prev: bool = proxy.get_property("CanGoPrevious").unwrap_or(false);
            let metadata: HashMap<String, OwnedValue> =
                proxy.get_property("Metadata").unwrap_or_default();

            let track_id = metadata
                .get("mpris:trackid")
                .and_then(|v| v.try_clone().ok())
                .and_then(|v| OwnedObjectPath::try_from(v).ok())
                .map(|p| {
                    p.as_str()
                        .strip_prefix("/app/lyra/track/")
                        .unwrap_or(p.as_str())
                        .to_string()
                });
            let duration_ms = metadata
                .get("mpris:length")
                .and_then(|v| i64::try_from(v).ok())
                .map(|us| (us.max(0) / 1_000) as u64)
                .unwrap_or(0);
            let title = metadata
                .get("xesam:title")
                .and_then(|v| v.try_clone().ok())
                .and_then(|v| String::try_from(v).ok());
            let artist = metadata
                .get("xesam:artist")
                .and_then(|v| v.try_clone().ok())
                .and_then(|v| Vec::<String>::try_from(v).ok())
                .and_then(|mut list| list.drain(..).next());
            let album = metadata
                .get("xesam:album")
                .and_then(|v| v.try_clone().ok())
                .and_then(|v| String::try_from(v).ok());
            let quality = metadata
                .get("xesam:comment")
                .and_then(|v| v.try_clone().ok())
                .and_then(|v| Vec::<String>::try_from(v).ok())
                .and_then(|mut list| list.drain(..).next())
                .filter(|s| !s.is_empty())
                .map(|label| QualitySnapshot {
                    label,
                    ..QualitySnapshot::default()
                });

            Ok(ControlStatus {
                state,
                track_id,
                title,
                artist,
                album,
                position_ms: (pos_us.max(0) / 1_000) as u64,
                duration_ms,
                volume,
                shuffle: false,
                repeat: RepeatMode::Off,
                quality,
                can_next,
                can_prev,
            })
        }

        pub fn queue(&self) -> Result<Vec<QueueEntry>, String> {
            if let Ok(proxy) = self.control_proxy()
                && let Ok(json) = proxy.call::<_, _, String>("QueueJson", &())
                && let Ok(entries) = serde_json::from_str::<Vec<QueueEntry>>(&json)
            {
                return Ok(entries);
            }
            let status = self.status()?;
            let Some(id) = status.track_id else {
                return Ok(Vec::new());
            };
            Ok(vec![QueueEntry {
                id,
                title: status.title.unwrap_or_default(),
                artist: status.artist.unwrap_or_default(),
                album: status.album.unwrap_or_default(),
                duration_ms: status.duration_ms,
                current: true,
            }])
        }
    }
}

#[cfg(not(target_os = "linux"))]
mod platform {
    use lyra_mpris::{ControlStatus, QueueEntry};

    use crate::cli::{SeekTarget, VolumeTarget};

    pub fn is_gui_running() -> bool {
        false
    }

    #[derive(Clone)]
    pub struct RemoteClient;

    impl RemoteClient {
        pub fn connect() -> Result<Self, String> {
            Err("D-Bus remote control is only available on Linux".to_string())
        }
        pub fn play(&self) -> Result<(), String> {
            Err("D-Bus remote control is only available on Linux".to_string())
        }
        pub fn play_track(&self, _track_id: &str) -> Result<(), String> {
            Err("D-Bus remote control is only available on Linux".to_string())
        }
        pub fn pause(&self) -> Result<(), String> {
            Err("D-Bus remote control is only available on Linux".to_string())
        }
        pub fn toggle(&self) -> Result<(), String> {
            Err("D-Bus remote control is only available on Linux".to_string())
        }
        pub fn next(&self) -> Result<(), String> {
            Err("D-Bus remote control is only available on Linux".to_string())
        }
        pub fn prev(&self) -> Result<(), String> {
            Err("D-Bus remote control is only available on Linux".to_string())
        }
        pub fn stop(&self) -> Result<(), String> {
            Err("D-Bus remote control is only available on Linux".to_string())
        }
        pub fn seek(&self, _target: SeekTarget) -> Result<(), String> {
            Err("D-Bus remote control is only available on Linux".to_string())
        }
        pub fn volume(&self) -> Result<u8, String> {
            Err("D-Bus remote control is only available on Linux".to_string())
        }
        pub fn set_volume(&self, _target: VolumeTarget) -> Result<u8, String> {
            Err("D-Bus remote control is only available on Linux".to_string())
        }
        pub fn status(&self) -> Result<ControlStatus, String> {
            Err("D-Bus remote control is only available on Linux".to_string())
        }
        pub fn queue(&self) -> Result<Vec<QueueEntry>, String> {
            Err("D-Bus remote control is only available on Linux".to_string())
        }
    }
}

pub use platform::{RemoteClient, is_gui_running};

/// Executes a remote control CLI command and returns formatted output.
pub fn run_remote_command(
    client: &RemoteClient,
    command: &Command,
    json: bool,
) -> Result<String, String> {
    match command {
        Command::Play { target: None } => {
            client.play()?;
            Ok(String::new())
        }
        Command::Play { target: Some(id) } => {
            client.play_track(id)?;
            Ok(String::new())
        }
        Command::Pause => {
            client.pause()?;
            Ok(String::new())
        }
        Command::Toggle => {
            client.toggle()?;
            Ok(String::new())
        }
        Command::Next => {
            client.next()?;
            Ok(String::new())
        }
        Command::Prev => {
            client.prev()?;
            Ok(String::new())
        }
        Command::Stop => {
            client.stop()?;
            Ok(String::new())
        }
        Command::Seek(target) => {
            client.seek(*target)?;
            Ok(String::new())
        }
        Command::Vol(target) => {
            let vol = client.set_volume(*target)?;
            if json {
                Ok(format!("{{\"volume\":{vol}}}\n"))
            } else {
                Ok(format!("{vol}%\n"))
            }
        }
        Command::Status => {
            let status: ControlStatus = client.status()?;
            if json {
                let text = serde_json::to_string_pretty(&status).map_err(|e| e.to_string())?;
                Ok(format!("{text}\n"))
            } else {
                Ok(format_status_human(&status))
            }
        }
        Command::Queue => {
            let entries: Vec<QueueEntry> = client.queue()?;
            if json {
                let text = serde_json::to_string_pretty(&entries).map_err(|e| e.to_string())?;
                Ok(format!("{text}\n"))
            } else {
                Ok(format_queue_human(&entries))
            }
        }
        _ => Err(
            "this command requires catalog access and cannot be forced with `--remote`".to_string(),
        ),
    }
}
