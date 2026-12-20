//! Desktop integration: MPRIS2, MiniPlayer windowing, system tray, and notifications.

use std::time::Duration;

use lyra_core::Track;
use rune::{AppHandle, Tx, WindowHandle};

use super::{Lyra, Panel};
use crate::notify::{format_window_title, notice_for, should_notify, window_title_matches};
use crate::tray::TrayController;
use crate::ui::mini::MiniStyle;

impl Lyra {
    // ── MPRIS2 ──────────────────────────────────────────────────────────────

    pub fn start_mpris(&mut self, handle: AppHandle<Lyra>) {
        let cb = handle.clone();
        if let Err(e) = rune::task::spawn("mpris-init", move || {
            match lyra_mpris::Mpris::start(move |cmd| match cmd {
                lyra_mpris::Command::Raise => cb.open(),
                lyra_mpris::Command::Quit => cb.quit(),
                other => cb.update(move |s, tx| {
                    s.handle_mpris(other);
                    if s.prefs_save_at.is_some() {
                        tx.wake_after(Duration::from_millis(650));
                    }
                }),
            }) {
                Ok(mpris) => handle.update_if(move |s, _| {
                    s.mpris = Some(mpris);
                    s.sync_mpris();
                    false
                }),
                Err(e) => log::warn!("MPRIS unavailable: {e}"),
            }
        }) {
            log::warn!("failed to spawn MPRIS startup: {e}");
        }
    }

    pub fn handle_mpris(&mut self, cmd: lyra_mpris::Command) {
        match cmd {
            lyra_mpris::Command::Play => {
                if !self.is_playing() {
                    self.toggle_play();
                }
            }
            lyra_mpris::Command::Pause => {
                if self.is_playing() {
                    self.toggle_play();
                }
            }
            lyra_mpris::Command::PlayPause => self.toggle_play(),
            lyra_mpris::Command::Stop => self.stop_playback(),
            lyra_mpris::Command::Next => self.next(),
            lyra_mpris::Command::Previous => self.prev(),
            lyra_mpris::Command::Seek(offset_us) => self.seek_by(offset_us as f64 / 1000.0),
            lyra_mpris::Command::SetPosition(pos) => self.seek_ms(pos.as_secs_f64() * 1000.0),
            lyra_mpris::Command::SetVolume(vol) => {
                self.set_volume(vol as f32);
                self.save_soon();
                self.dirty = true;
            }
            lyra_mpris::Command::PlayTrack(id) => self.play_track_from_control(id),
            lyra_mpris::Command::Raise | lyra_mpris::Command::Quit => {}
        }
    }

    fn find_cached_track(&self, id: &str) -> Option<Track> {
        if let Some(now) = &self.now
            && now.id == id
        {
            return Some(now.clone());
        }
        if let Some(songs) = self.lib_songs.ready()
            && let Some(t) = songs
                .iter()
                .find(|t| t.id == id || t.cloud_id.as_deref() == Some(id))
        {
            return Some(t.clone());
        }
        if let Some(res) = self.results.ready()
            && let Some(t) = res.songs.iter().find(|t| t.id == id)
        {
            return Some(t.clone());
        }
        for album in self.albums.values().filter_map(super::Load::ready) {
            if let Some(t) = album.tracks.iter().find(|t| t.id == id) {
                return Some(t.clone());
            }
        }
        for playlist in self.playlists.values().filter_map(super::Load::ready) {
            if let Some(t) = playlist.tracks.iter().find(|t| t.id == id) {
                return Some(t.clone());
            }
        }
        None
    }

    fn play_track_from_control(&mut self, id: String) {
        let id = id.trim().to_string();
        if id.is_empty() {
            return;
        }
        if let Some(track) = self.find_cached_track(&id) {
            self.play_tracks(vec![track], crate::queue::Start::Track(0));
            return;
        }
        let epoch = self.catalog_gen;
        self.spawn(
            "control-play-track",
            move |be| be.catalog.song(&id),
            move |s, res| {
                if epoch != s.catalog_gen {
                    return false;
                }
                match res {
                    Ok(track) => {
                        s.play_tracks(vec![track], crate::queue::Start::Track(0));
                        true
                    }
                    Err(e) => {
                        log::warn!("control PlayTrack failed: {e}");
                        s.show_toast(e.to_string());
                        true
                    }
                }
            },
        );
    }

    pub fn sync_mpris(&self) {
        let Some(mpris) = &self.mpris else { return };
        let mut status = self.status.clone();
        status.position =
            Duration::from_millis(self.progress.position_ms(self.clock).max(0.0) as u64);
        if status.duration.is_zero() {
            let dur = self.progress.duration_ms();
            if dur > 0.0 {
                status.duration = Duration::from_millis(dur as u64);
            }
        }
        if status.quality.is_none() {
            status.quality = self.quality.clone();
        }
        mpris.update(
            self.now.as_ref(),
            &status,
            f64::from(self.volume),
            self.queue.can_next(),
            self.queue.can_prev(),
        );
        let repeat = match self.queue.repeat() {
            crate::queue::Repeat::Off => lyra_mpris::RepeatMode::Off,
            crate::queue::Repeat::All => lyra_mpris::RepeatMode::All,
            crate::queue::Repeat::One => lyra_mpris::RepeatMode::One,
        };
        let upcoming = self.queue.upcoming_refs(50);
        mpris.update_control(self.queue.shuffle(), repeat, self.now.as_ref(), &upcoming);
    }

    // ── MiniPlayer, notifications, window title & system tray ───────────────

    pub fn set_window_handle(&mut self, wh: WindowHandle) {
        if self.mini.active && self.mini.on_top {
            wh.set_always_on_top(true);
        }
        self.window_handle = Some(wh);
    }

    pub fn toggle_miniplayer(&mut self, tx: &mut Tx) {
        let next = !self.mini.active;
        self.set_miniplayer(next, tx);
    }

    pub fn set_miniplayer(&mut self, active: bool, tx: &mut Tx) {
        if self.mini.active == active {
            return;
        }
        self.mini.active = active;
        self.menu = None;
        if active {
            self.fullscreen = false;
            self.sidebar_overlay = false;
            self.panel = Panel::None;
            if tx.window_maximized() {
                tx.toggle_maximized();
            }
            tx.set_window_size_limits(Some(crate::ui::mini::MIN_SIZE), None);
            tx.resize_window(self.mini.target_size());
            if let Some(wh) = &self.window_handle {
                wh.set_always_on_top(self.mini.on_top);
            }
        } else {
            self.mini.panel = Panel::None;
            if let Some(wh) = &self.window_handle {
                wh.set_always_on_top(false);
            }
            tx.set_window_size_limits(Some((560.0, 520.0)), None);
            let scale = tx.scale().max(1.0);
            if let Some((x, y, w, h, maximized)) = self.window {
                let lw = (w as f32 / scale).max(560.0);
                let lh = (h as f32 / scale).max(520.0);
                tx.set_window_frame([x as f32 / scale, y as f32 / scale, lw, lh]);
                if maximized && !tx.window_maximized() {
                    tx.toggle_maximized();
                }
            } else {
                tx.resize_window((1440.0, 900.0));
            }
        }
        self.sync_tray();
        self.save_soon();
    }

    pub fn set_mini_style(&mut self, style: MiniStyle, tx: &mut Tx) {
        if self.mini.style == style {
            return;
        }
        self.mini.style = style;
        if self.mini.active {
            tx.resize_window(self.mini.target_size());
        }
        self.save_soon();
    }

    pub fn toggle_mini_on_top(&mut self) {
        self.mini.on_top = !self.mini.on_top;
        if self.mini.active
            && let Some(wh) = &self.window_handle
        {
            wh.set_always_on_top(self.mini.on_top);
        }
        self.save_soon();
    }

    pub fn toggle_mini_panel(&mut self, panel: Panel, tx: &mut Tx) {
        let next = if self.mini.panel == panel {
            Panel::None
        } else {
            panel
        };
        if self.mini.panel != next {
            self.mini.panel = next;
            if self.mini.active {
                tx.resize_window(self.mini.target_size());
            }
        }
    }

    pub fn start_tray(&mut self, handle: AppHandle<Lyra>) {
        let cb = handle.clone();
        if let Err(e) = rune::task::spawn("tray-init", move || {
            if let Some(tray) = TrayController::start(cb) {
                handle.update_if(move |s, _| {
                    s.tray = Some(tray);
                    s.sync_tray();
                    false
                });
            }
        }) {
            log::warn!("failed to spawn tray startup: {e}");
        }
    }

    pub fn sync_desktop(&mut self, tx: &mut Tx) {
        if !window_title_matches(&self.last_window_title, self.now.as_ref()) {
            let title = format_window_title(self.now.as_ref());
            self.last_window_title = title.clone();
            tx.set_title(title);
        }
        self.sync_tray();
        self.sync_keep_awake();
        self.sync_discord();
    }

    pub fn toggle_discord(&mut self) {
        self.discord_presence = !self.discord_presence;
        self.sync_discord();
        self.save_soon();
    }

    fn sync_discord(&mut self) {
        if !self.discord_presence || self.sync || self.be.mock {
            self.discord = Default::default();
            return;
        }
        let song = self.now.as_ref().filter(|_| {
            self.status.state == lyra_core::PlayerState::Playing && self.settings.creds.signed_in()
        });
        self.discord.sync(
            song,
            self.play_seq,
            (self.progress.position_ms(self.clock) / 1000.0) as u64,
            (self.progress.duration_ms() / 1000.0) as u64,
            &self.settings.creds.storefront,
        );
    }

    /// Holds automatic suspend off while a song plays. Runs once per frame from `poll`, after every
    /// state change of the turn, so a song ending and the next one starting keep one hold.
    /// Headless renders never take one.
    pub(super) fn sync_keep_awake(&mut self) {
        let want = !self.sync && crate::keep_awake::wants_awake(self.status.state);
        self.keep_awake.set(want);
    }

    pub(super) fn sync_tray(&mut self) {
        let Some(tray) = self.tray.as_mut() else {
            return;
        };
        let playing = matches!(
            self.status.state,
            lyra_core::PlayerState::Playing | lyra_core::PlayerState::Loading
        );
        let title = self.now.as_ref().map_or("", |t| t.title.as_str());
        let artist = self.now.as_ref().map_or("", |t| t.artist.as_str());
        tray.sync_parts(
            title,
            artist,
            playing,
            self.now.is_some(),
            self.queue.can_next(),
            self.mini.active,
        );
    }

    pub(super) fn maybe_notify_track(&mut self, track: &Track) {
        if !should_notify(
            self.notifications,
            self.window_focused,
            self.sync,
            self.last_notified_track.as_deref(),
            track,
        ) {
            return;
        }
        self.last_notified_track = Some(track.id.clone());
        self.notifier.send(&self.be, notice_for(track));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::Saved;
    use crate::backend::Backend;

    #[test]
    fn mpris_set_volume_and_nudge_volume_schedule_prefs_saving() {
        let mut app = Lyra::new(Backend::mock(), Saved::default());
        assert!(app.prefs_save_at.is_none());
        assert!(!app.dirty);

        app.handle_mpris(lyra_mpris::Command::SetVolume(0.42));
        assert!((app.volume - 0.42).abs() < 1e-6);
        assert!(
            app.prefs_save_at.is_some(),
            "MPRIS SetVolume must schedule a prefs.json write"
        );
        assert!(app.dirty, "MPRIS SetVolume must mark state dirty");

        app.handle_mpris(lyra_mpris::Command::SetVolume(1.5));
        assert!((app.volume - 1.0).abs() < 1e-6);
        app.handle_mpris(lyra_mpris::Command::SetVolume(-0.25));
        assert!(app.volume.abs() < 1e-6);

        app.prefs_save_at = None;
        app.dirty = false;
        app.nudge_volume(0.15);
        assert!((app.volume - 0.15).abs() < 1e-6);
        assert!(
            app.prefs_save_at.is_some(),
            "nudge_volume must schedule a prefs.json write"
        );
        assert!(app.dirty, "nudge_volume must mark state dirty");
    }
}
