//! Follows the engine's crossfade and AutoMix overlaps for the animation in `ui::automix`.

use lyra_core::{PlayerState, PlayerStatus, Track};

use super::Lyra;
use crate::automix::Mix;
use crate::queue::Repeat;

impl Lyra {
    /// Applies the overlap an accepted status poll reports. `before` is the song that was playing
    /// before this poll, which is the outgoing one when the poll also changed the track.
    /// Returns whether the view must commit.
    pub(super) fn sync_mix(&mut self, st: &PlayerStatus, before: Option<Track>) -> bool {
        let playing = st.state == PlayerState::Playing;
        let Some(blend) = st
            .blend
            .as_ref()
            .filter(|_| playing || st.state == PlayerState::Paused)
        else {
            return self.mix.take().is_some();
        };
        let handed_over = st.transition_seq >= blend.transition_seq;
        // Until it takes over, the incoming song must still be one the queue would accept.
        // Otherwise the app starts another song when the engine hands over.
        let next = (!handed_over)
            .then(|| self.heard_next(&blend.to_id).cloned())
            .flatten();
        if let Some(mix) = self.mix.as_mut().filter(|m| m.is(blend)) {
            if handed_over || next.is_some() {
                let handed_now = handed_over != mix.handed_over;
                mix.handed_over = handed_over;
                return mix.sync(f64::from(blend.progress()), playing, self.clock) || handed_now;
            }
            self.mix = None;
            return true;
        }
        let now = self.now.clone();
        let (from, to) = if handed_over {
            (before, now)
        } else {
            (now, next)
        };
        let (Some(from), Some(to)) = (
            from.filter(|tr| tr.id == blend.from_id),
            to.filter(|tr| tr.id == blend.to_id),
        ) else {
            return self.mix.take().is_some();
        };
        self.want_art(to.artwork.as_ref(), crate::art::LARGE);
        self.load_lyrics(&to.id);
        self.mix = Some(Mix::new(from, to, blend, handed_over, playing, self.clock));
        true
    }

    /// Ends the animation at once: the user skipped, sought, stopped or moved the output, which
    /// cuts the overlap short. A poll already on its way still describes the old audio.
    pub(super) fn end_mix(&mut self) {
        self.mix = None;
        self.mix_stale = self.status_in_flight;
    }

    /// The queued song that takes over if the engine moves to `id`.
    fn heard_next(&self, id: &str) -> Option<&Track> {
        let next = self.queue.next_on_end();
        if next.is_some_and(|tr| tr.id == id) {
            return next;
        }
        if self.repeat() == Repeat::One {
            return None;
        }
        self.queue
            .upcoming_refs(64)
            .into_iter()
            .find(|tr| tr.id == id)
    }
}

#[cfg(test)]
#[path = "automix_tests.rs"]
mod tests;
