//! Apple's analysis of the playing and the next song, fetched once for AutoMix.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

use lyra_core::SongAnalysis;

use crate::{Signal, lock};

const CAP: usize = 32;
/// A lookup that failed is tried again after this long.
const RETRY_AFTER: Duration = Duration::from_secs(60);

#[derive(Clone)]
enum Slot {
    Loading,
    /// `None` when Apple has not analysed the song.
    Known(Option<Arc<SongAnalysis>>),
    Failed(Instant),
}

#[derive(Default)]
pub(crate) struct Analyses(Mutex<HashMap<String, Slot>>);

/// Where a lookup stands.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Lookup {
    Loading,
    Known(Arc<SongAnalysis>),
    Missing,
}

impl Analyses {
    /// The analysis of `id`. Starts `fetch` on its own thread when it is not known yet.
    #[cfg(test)]
    pub(crate) fn get(
        self: &Arc<Self>,
        id: &str,
        fetch: impl FnOnce() -> Result<Option<SongAnalysis>, String> + Send + 'static,
    ) -> Lookup {
        self.get_with_wake(id, None, fetch)
    }

    /// Like [`Self::get`], notifying `wake` as soon as the background lookup finishes.
    pub(crate) fn get_with_wake(
        self: &Arc<Self>,
        id: &str,
        wake: Option<Signal>,
        fetch: impl FnOnce() -> Result<Option<SongAnalysis>, String> + Send + 'static,
    ) -> Lookup {
        let mut slots = lock(&self.0);
        match slots.get(id) {
            Some(Slot::Loading) => return Lookup::Loading,
            Some(Slot::Known(Some(song))) => return Lookup::Known(song.clone()),
            Some(Slot::Known(None)) => return Lookup::Missing,
            Some(Slot::Failed(at)) if at.elapsed() < RETRY_AFTER => return Lookup::Missing,
            _ => {}
        }
        if slots.len() >= CAP {
            slots.retain(|_, slot| matches!(slot, Slot::Loading));
        }
        slots.insert(id.to_owned(), Slot::Loading);
        drop(slots);
        let (all, key) = (self.clone(), id.to_owned());
        let spawned = thread::Builder::new()
            .name("lyra-analysis".into())
            .spawn(move || {
                let slot = match fetch() {
                    Ok(song) => Slot::Known(song.map(Arc::new)),
                    Err(e) => {
                        log::debug!("no analysis of {key}: {e}");
                        Slot::Failed(Instant::now())
                    }
                };
                lock(&all.0).insert(key, slot);
                if let Some(wake) = wake {
                    wake.notify();
                }
            });
        if spawned.is_ok() {
            return Lookup::Loading;
        }
        lock(&self.0).insert(id.to_owned(), Slot::Failed(Instant::now()));
        Lookup::Missing
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wait(all: &Arc<Analyses>, id: &str) -> Lookup {
        for _ in 0..500 {
            match all.get(id, || panic!("asked twice")) {
                Lookup::Loading => thread::sleep(Duration::from_millis(2)),
                done => return done,
            }
        }
        panic!("never finished")
    }

    #[test]
    fn each_song_is_asked_for_once() {
        let all = Arc::new(Analyses::default());
        let song = SongAnalysis {
            duration: 3.0,
            ..SongAnalysis::default()
        };
        let known = song.clone();
        assert_eq!(all.get("1", move || Ok(Some(song))), Lookup::Loading);
        assert_eq!(wait(&all, "1"), Lookup::Known(Arc::new(known)));
        assert_eq!(all.get("2", || Ok(None)), Lookup::Loading);
        assert_eq!(wait(&all, "2"), Lookup::Missing);
        assert_eq!(all.get("3", || Err("offline".into())), Lookup::Loading);
        assert_eq!(wait(&all, "3"), Lookup::Missing);
    }

    #[test]
    fn only_so_many_are_kept() {
        let all = Arc::new(Analyses::default());
        for id in 0..CAP * 2 {
            let id = id.to_string();
            all.get(&id, || Ok(None));
            wait(&all, &id);
        }
        assert!(lock(&all.0).len() <= CAP);
    }
}
