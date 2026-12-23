//! The sample rates PipeWire is set up to run at.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::{Duration, Instant},
};

use pipewire::{
    core::{CoreRc, PW_ID_CORE},
    loop_::Timeout,
    main_loop::MainLoopRc,
    metadata::{Metadata, MetadataListener},
    types::ObjectType,
};

use crate::Result;

const TIMEOUT: Duration = Duration::from_millis(500);

/// Whether `clock.allowed-rates` has `rate`. Takes two server round trips, a few milliseconds.
pub(crate) fn allowed(mainloop: &MainLoopRc, core: &CoreRc, rate: u32) -> Result<bool> {
    let registry = core.get_registry_rc()?;
    let found = Rc::new(Cell::new(false));
    let bound: Rc<RefCell<Option<(Metadata, MetadataListener)>>> = Rc::default();
    let (weak, slot, result) = (registry.downgrade(), bound.clone(), found.clone());
    let _registry_listener = registry
        .add_listener_local()
        .global(move |global| {
            let settings = global.type_ == ObjectType::Metadata
                && global.props.and_then(|p| p.get("metadata.name")) == Some("settings");
            if !settings {
                return;
            }
            let Some(metadata) = weak
                .upgrade()
                .and_then(|r| r.bind::<Metadata, _>(global).ok())
            else {
                return;
            };
            let result = result.clone();
            let listener = metadata
                .add_listener_local()
                .property(move |_, key, _, value| {
                    if key == Some("clock.allowed-rates") {
                        result.set(value.is_some_and(|list| lists(list, rate)));
                    }
                    0
                })
                .register();
            *slot.borrow_mut() = Some((metadata, listener));
        })
        .register();
    let synced = Rc::new(Cell::new(None));
    let done = synced.clone();
    let _core_listener = core
        .add_listener_local()
        .done(move |id, seq| {
            if id == PW_ID_CORE {
                done.set(Some(seq.seq()));
            }
        })
        .register();
    // The first round trip announces the settings, the second one delivers them.
    let deadline = Instant::now() + TIMEOUT;
    for _ in 0..2 {
        let pending = core.sync(0)?.seq();
        while synced.get() != Some(pending) {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() || mainloop.loop_().iterate(Timeout::Finite(left)) < 0 {
                return Ok(false);
            }
        }
    }
    bound.borrow_mut().take();
    Ok(found.get())
}

/// `list` is PipeWire's own notation, such as `[ 44100, 48000 ]`.
fn lists(list: &str, rate: u32) -> bool {
    list.split(|c: char| !c.is_ascii_digit())
        .any(|n| n.parse() == Ok(rate))
}

#[cfg(test)]
mod tests {
    use super::lists;

    #[test]
    fn reads_pipewires_list() {
        assert!(lists("[ 44100, 48000, 96000 ]", 44_100));
        assert!(lists("[ 48000 ]", 48_000));
        assert!(!lists("[ 48000 ]", 44_100));
        assert!(!lists("[ 441000 ]", 44_100));
        assert!(!lists("", 48_000));
    }
}
