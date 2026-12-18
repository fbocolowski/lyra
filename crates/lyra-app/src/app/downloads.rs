use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use lyra_core::{
    Track,
    downloads::{Collection, Kind, Pin, Progress},
};
use rune::Tx;

use super::{Load, Lyra, Page};
use crate::queue::Start;
use crate::ui::menu::MenuTarget;

#[derive(Default)]
pub struct State {
    pub collections: Load<Vec<Collection>>,
    pub active: Option<Job>,
    pub selected: Option<Pin>,
    pub problem: Option<String>,
    removing: bool,
    revision: u64,
    pub cache_size: Load<u64>,
    cache_busy: bool,
    next_cache_check: f64,
}

impl State {
    pub fn busy(&self) -> bool {
        self.active.is_some() || self.removing
    }
}

pub struct Job {
    pub pin: Pin,
    pub title: String,
    pub progress: Progress,
    pending: Arc<Mutex<Progress>>,
}

#[derive(Clone, Copy)]
enum CacheAction {
    Size,
    Limit(u32),
    Clear,
}

impl Lyra {
    pub(super) fn boot_downloads(&mut self) {
        if self.be.mock {
            return;
        }
        self.load_downloads();
        self.update_cache(CacheAction::Limit(self.media_cache_gib));
    }

    pub fn load_downloads(&mut self) {
        if self.be.mock
            || self.downloads.busy()
            || matches!(self.downloads.collections, Load::Loading | Load::Ready(_))
        {
            return;
        }
        self.downloads.collections = Load::Loading;
        let revision = self.downloads.revision;
        self.spawn(
            "load downloads",
            |_| list(),
            move |s, result| {
                if revision != s.downloads.revision {
                    return false;
                }
                s.receive_downloads(result);
                true
            },
        );
    }

    fn receive_downloads(&mut self, result: lyra_core::Result<Vec<Collection>>) {
        if let Ok(items) = &result
            && (self.sync || self.page == Page::Library(super::LibTab::Downloaded))
        {
            self.want_arts(
                items.iter().map(|entry| entry.artwork.as_ref()),
                crate::art::SMALL,
                16,
            );
        }
        self.downloads.collections = Load::from(result);
    }

    pub fn pin_target(&mut self, target: &MenuTarget) {
        let Some(pin) = pin_for(target) else {
            return;
        };
        if self.be.mock || self.downloads.busy() {
            return;
        }
        let (title, artwork, mut tracks) = match target {
            MenuTarget::Track { track, .. } => (
                track.title.clone(),
                track.artwork.clone(),
                vec![(**track).clone()],
            ),
            MenuTarget::Album(id) => {
                let Some(album) = self.albums.get(id).and_then(Load::ready) else {
                    return;
                };
                (
                    album.title.clone(),
                    album.artwork.clone(),
                    album.tracks.clone(),
                )
            }
            MenuTarget::Playlist(id) => {
                let Some(playlist) = self.playlists.get(id).and_then(Load::ready) else {
                    return;
                };
                (
                    playlist.title.clone(),
                    playlist.artwork.clone(),
                    playlist.tracks.clone(),
                )
            }
            _ => return,
        };
        tracks.retain(downloadable_song);
        if tracks.is_empty() {
            self.show_toast("There are no downloadable songs here.");
            return;
        }
        self.downloads.revision = self.downloads.revision.wrapping_add(1);
        self.downloads.problem = None;
        let expected = tracks.len();
        let collection = Collection {
            pin: pin.clone(),
            title: title.clone(),
            artwork,
            tracks,
            expected,
        };
        let progress = Progress {
            songs: expected,
            ..Progress::default()
        };
        let pending = Arc::new(Mutex::new(progress));
        self.downloads.active = Some(Job {
            pin,
            title,
            progress,
            pending: pending.clone(),
        });
        let quality = self.playback_pref();
        self.show_toast("Downloading music. View progress in Downloaded.");
        self.spawn(
            "download music",
            move |be| {
                #[cfg(feature = "real")]
                let result = match &be.native {
                    Some(native) => native.download(
                        collection,
                        quality,
                        |art| be.catalog.image(&art.url(crate::art::LARGE)).ok(),
                        |p| *pending.lock().unwrap_or_else(|e| e.into_inner()) = p,
                    ),
                    None => Ok(()),
                };
                #[cfg(not(feature = "real"))]
                let result: lyra_core::Result<()> = {
                    let _ = (be, collection, quality, pending);
                    Ok(())
                };
                (result, list())
            },
            |s, (result, list)| {
                s.downloads.active = None;
                s.receive_downloads(list);
                match result {
                    Ok(()) => s.show_toast("Download complete"),
                    Err(e) => {
                        let message = format!("Download incomplete. {e}");
                        s.downloads.problem = Some(message.clone());
                        s.show_toast(message);
                    }
                }
                true
            },
        );
    }

    pub fn remove_download(&mut self, pin: Pin) {
        if self.be.mock || self.downloads.busy() {
            return;
        }
        self.downloads.revision = self.downloads.revision.wrapping_add(1);
        self.downloads.removing = true;
        self.spawn(
            "remove download",
            move |_| remove(&pin),
            |s, result| {
                s.downloads.removing = false;
                match result {
                    Ok(collections) => {
                        if s.downloads
                            .selected
                            .as_ref()
                            .is_some_and(|pin| !collections.iter().any(|c| &c.pin == pin))
                        {
                            s.downloads.selected = None;
                        }
                        s.downloads.problem = None;
                        s.receive_downloads(Ok(collections));
                        s.show_toast("Download removed");
                    }
                    Err(e) => s.show_toast(e.to_string()),
                }
                true
            },
        );
    }

    pub fn play_download(&mut self, pin: &Pin, start: Start) {
        if let Some(collection) = self
            .downloads
            .collections
            .ready()
            .and_then(|items| items.iter().find(|c| &c.pin == pin))
        {
            self.play_tracks(collection.tracks.clone(), start);
        }
    }

    pub fn set_media_cache_limit(&mut self, gib: u32) {
        if self.downloads.cache_busy || self.media_cache_gib == gib {
            return;
        }
        self.media_cache_gib = gib;
        self.save_soon();
        self.update_cache(CacheAction::Limit(gib));
    }

    pub fn clear_media_cache(&mut self) {
        if !self.downloads.cache_busy {
            self.update_cache(CacheAction::Clear);
        }
    }

    pub fn refresh_media_cache(&mut self) {
        if !self.downloads.cache_busy {
            self.update_cache(CacheAction::Size);
        }
    }

    fn update_cache(&mut self, action: CacheAction) {
        if self.be.mock {
            return;
        }
        self.downloads.cache_busy = true;
        self.downloads.next_cache_check = self.clock + 5.0;
        self.spawn(
            "media cache size",
            move |_| cache(action),
            |s, result| {
                s.downloads.cache_busy = false;
                s.downloads.cache_size = Load::from(result);
                true
            },
        );
    }

    pub fn tick_downloads(&mut self, tx: &mut Tx) -> bool {
        // Only re-scan the media cache periodically on Settings while audio or a download
        // is actually writing to disk; idle Settings stays completely asleep.
        if !self.be.mock
            && self.page == Page::Settings
            && (self.is_playing() || self.downloads.active.is_some())
        {
            if self.clock >= self.downloads.next_cache_check {
                self.refresh_media_cache();
            }
            let wait = (self.downloads.next_cache_check - self.clock).clamp(0.5, 5.0);
            tx.wake_after(Duration::from_secs_f64(wait));
        }
        let Some(job) = &mut self.downloads.active else {
            return false;
        };
        tx.wake_after(Duration::from_millis(250));
        let latest = *job.pending.lock().unwrap_or_else(|e| e.into_inner());
        let changed = job.progress != latest;
        job.progress = latest;
        changed
    }
}

pub fn pin_for(target: &MenuTarget) -> Option<Pin> {
    let (kind, id) = match target {
        MenuTarget::Track { track, .. } => (Kind::Song, &track.id),
        MenuTarget::Album(id) => (Kind::Album, id),
        MenuTarget::Playlist(id) => (Kind::Playlist, id),
        _ => return None,
    };
    Some(Pin {
        kind,
        id: id.clone(),
    })
}

pub(crate) fn downloadable_song(track: &Track) -> bool {
    track.playable()
        && !track.is_music_video
        && !track.id.is_empty()
        && track.id.bytes().all(|b| b.is_ascii_digit())
}

fn list() -> lyra_core::Result<Vec<Collection>> {
    #[cfg(feature = "real")]
    {
        lyra_player::download_store()?
            .list()
            .map_err(download_error)
    }
    #[cfg(not(feature = "real"))]
    Ok(Vec::new())
}

fn remove(pin: &Pin) -> lyra_core::Result<Vec<Collection>> {
    #[cfg(feature = "real")]
    lyra_player::download_store()?
        .remove(pin)
        .map_err(download_error)?;
    #[cfg(not(feature = "real"))]
    let _ = pin;
    list()
}

#[cfg(feature = "real")]
fn download_error(error: impl std::fmt::Display) -> lyra_core::Error {
    lyra_core::Error::Other(error.to_string())
}

fn cache(action: CacheAction) -> lyra_core::Result<u64> {
    #[cfg(feature = "real")]
    {
        use lyra_player::media_cache;
        match action {
            CacheAction::Size => media_cache::used(),
            CacheAction::Limit(gib) => media_cache::set_limit(u64::from(gib) << 30),
            CacheAction::Clear => media_cache::clear().map(|()| 0),
        }
        .map_err(download_error)
    }
    #[cfg(not(feature = "real"))]
    {
        if let CacheAction::Limit(gib) = action {
            let _ = gib;
        }
        Ok(0)
    }
}
