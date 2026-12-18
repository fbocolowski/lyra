//! Prepare the next queue entry while the current player has audio to spare.

use crate::{
    Cancel, Cancels, Prefetched, Resolver,
    adapt::{Live, Renditions, bitrate},
    lock, track_want,
};
use lyra_audio::{Decoder, Handoff};
use lyra_core::PlaybackPref;
use lyra_fairplay::FairPlay;
use lyra_stream::{
    meter::Meter,
    stream::{Download, Track, Want},
};
use std::{
    sync::{Arc, Mutex},
    thread,
    time::Duration,
};

const POLL: Duration = Duration::from_millis(500);
const SETTLE: Duration = Duration::from_secs(3);
const STREAM_MARGIN: Duration = Duration::from_secs(30);
const STREAM_LEAD: Duration = Duration::from_secs(5);
const FILE_LEAD: Duration = Duration::from_millis(125);

/// The opening of an encrypted track, kept for the next player to consume.
pub(crate) struct Head {
    pub id: String,
    pub desired: PlaybackPref,
    pub want: Want,
    pub track: Track,
    pub renditions: Renditions,
    pub download: Download,
    _warmup: Option<Cancel>,
}

/// Takes the head for the same entry and quality setting. A mismatched head is
/// dropped, stopping its download.
pub(crate) fn take_head(
    prefetched: &Mutex<Prefetched>,
    id: &str,
    desired: PlaybackPref,
) -> Option<Head> {
    lock(prefetched)
        .head
        .take()
        .filter(|h| h.id == id && h.desired == desired)
}

pub(crate) struct Prebuffer {
    pub resolver: Resolver,
    pub fairplay: Option<Arc<FairPlay>>,
    pub live: Arc<Mutex<Live>>,
    pub decoded: Handoff,
    pub cancels: Arc<Cancels>,
    pub remaining: Duration,
}

impl Prebuffer {
    pub fn spawn(self) {
        if let Err(e) = thread::Builder::new()
            .name("lyra-prebuffer".into())
            .spawn(move || self.run())
        {
            log::warn!("could not start prebuffering: {e}");
        }
    }

    fn run(self) {
        let mut attempted = None;
        while !self.cancels.is_stopped() {
            self.prepare_next(&mut attempted);
            thread::sleep(POLL);
        }
    }

    pub(super) fn prepare_next(&self, attempted: &mut Option<u64>) {
        // Files decode directly from their seekable reader. Their PCM must have
        // a head start before the next entry uses the network.
        let settle = if self.remaining.is_zero() {
            SETTLE
        } else {
            SETTLE.min(self.remaining / 2)
        };
        if self.cancels.is_stopped() || self.decoded.decoded() < settle {
            return;
        }
        let desired = {
            let live = lock(&self.live);
            if live.download.as_ref().is_some_and(|download| {
                !download.is_complete()
                    && (download.buffered() as f64 * 8.0)
                        < bitrate(&live.track) * STREAM_MARGIN.as_secs_f64()
            }) {
                return;
            }
            live.renditions.desired
        };

        let next = next_to_buffer(&lock(&self.resolver.resolved), desired, *attempted);
        let Some((generation, id, track)) = next else {
            return;
        };
        *attempted = Some(generation);
        if track.is_library_file() {
            self.warm_file(generation, desired, track);
        } else {
            self.prepare_stream(generation, id, desired, track);
        }
    }

    fn warm_file(&self, generation: u64, desired: PlaybackPref, track: Track) {
        let cancels = self.cancels.clone();
        let prefetched = self.resolver.resolved.clone();
        let key = track.song.id.clone();
        let result = (|| {
            // Let the demuxer locate the index and read the first playable bytes.
            // Dropping the reader commits those verified ranges to the shared cache.
            let reader = self
                .resolver
                .clone()
                .library_reader(&track, desired, move || {
                    cancels.is_stopped() || lock(&prefetched).generation != generation
                })?;
            let mut decoder = Decoder::library(reader, Duration::ZERO)?;
            while decoder.decoded() < FILE_LEAD && decoder.next_block()?.is_some() {}
            Ok::<_, Box<dyn std::error::Error>>(())
        })();
        if let Err(e) = result {
            log::debug!("cannot prebuffer library file {key}: {e}");
        }
    }

    fn prepare_stream(&self, generation: u64, id: String, desired: PlaybackPref, track: Track) {
        let resolved_want = track_want(&track, desired);
        let mut renditions = Renditions::new(desired, resolved_want, track);
        let (want, track) = renditions.pick_start(&self.resolver.agent, Meter::global().estimate());
        let Some(media) = track.media.as_ref() else {
            return;
        };
        if self.cancels.is_stopped() || lock(&self.resolver.resolved).generation != generation {
            return;
        }
        let init = media.ranges.first().map_or(0, |r| r.0);
        let ahead = bitrate(&track) / 8.0 * STREAM_LEAD.as_secs_f64();
        let cap = usize::try_from(init)
            .unwrap_or(0)
            .saturating_add(ahead as usize);
        let download = match Download::start_media(self.resolver.agent.clone(), media, 0, cap) {
            Ok(download) => download,
            Err(e) => {
                log::debug!("cannot download {id} ahead: {e}");
                return;
            }
        };
        let fairplay = self.fairplay.clone().or_else(|| {
            lock(&self.resolver.account)
                .as_ref()
                .and_then(|account| account.fairplay())
        });
        let warmup = fairplay.map(|fairplay| {
            let decryptor = fairplay.decryptor();
            let cancel = Cancel {
                keys: decryptor.canceller(),
                download: None,
            };
            track.warm_key(&decryptor);
            cancel
        });
        let mut cache = lock(&self.resolver.resolved);
        if cache.generation == generation && !self.cancels.is_stopped() && cache.head.is_none() {
            log::debug!("downloading the opening of {id} ahead");
            cache.head = Some(Head {
                _warmup: warmup,
                id,
                desired,
                want,
                track,
                renditions,
                download,
            });
        }
    }
}

/// A late resolution remains eligible. Mark only a resolved queue entry as attempted.
pub(super) fn next_to_buffer(
    cache: &Prefetched,
    desired: PlaybackPref,
    attempted: Option<u64>,
) -> Option<(u64, String, Track)> {
    if attempted == Some(cache.generation) || cache.head.is_some() {
        return None;
    }
    let id = cache.next.as_ref()?;
    let track = cache.tracks.get(&(id.clone(), desired))?;
    Some((cache.generation, id.clone(), track.clone()))
}
