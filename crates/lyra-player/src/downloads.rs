//! Resolve the pinned rendition with the same catalog credentials as streaming.

use lyra_core::{
    Artwork, PlaybackPref, Result,
    downloads::{Collection, Progress},
};
use lyra_stream::{downloads::Store, stream::Track};

use super::{NativePlayback, stream_err, wait_fairplay, wants_for};

pub use lyra_stream::cache as media_cache;

pub fn download_store() -> Result<Store> {
    Store::system().map_err(stream_err)
}

pub(super) fn pinned_track(id: &str) -> Result<Option<Track>> {
    Store::system()
        .ok()
        .map_or(Ok(None), |store| store.track(id).map_err(stream_err))
}

impl NativePlayback {
    pub fn download(
        &self,
        collection: Collection,
        pref: PlaybackPref,
        image: impl FnMut(&Artwork) -> Option<Vec<u8>>,
        progress: impl FnMut(Progress),
    ) -> Result<()> {
        let store = Store::system().map_err(stream_err)?;
        let account = self.account_opt();
        let credentials = self.tokens();
        let wants = wants_for(pref);
        store
            .pin(
                &self.agent,
                collection,
                |id| {
                    let (dev, user, storefront) = credentials
                        .as_ref()
                        .map_err(|_| lyra_stream::Error::Status(401))?;
                    let resolve = |want| {
                        Track::resolve_with_playlists(
                            &self.agent,
                            dev,
                            user,
                            storefront,
                            id,
                            want,
                            |id| {
                                wait_fairplay(account.as_ref()?, || false)
                                    .ok()??
                                    .hls_url(id)
                            },
                        )
                    };
                    let mut last_err = None;
                    for &want in &wants {
                        match resolve(want) {
                            Ok(resolved) => return Ok(resolved),
                            Err(lyra_stream::Error::Unavailable(msg)) => {
                                last_err = Some(lyra_stream::Error::Unavailable(msg));
                            }
                            Err(e) => return Err(e),
                        }
                    }
                    Err(last_err.unwrap_or_else(|| {
                        lyra_stream::Error::Unavailable("no supported stream rendition".into())
                    }))
                },
                image,
                progress,
            )
            .map_err(stream_err)
    }
}
