//! Keeps the computer from sleeping while a song plays. The display may still dim, blank
//! and lock as usual.
//!
//! Only automatic idle suspend is held off: the user can still pick Suspend or close the lid.
//!
//! [`KeepAwake`] only decides when to hold and when to let go; the hold itself comes from an
//! injected function, so the decision is tested without D-Bus. The real hold is
//! [`system_hold`].

use lyra_core::PlayerState;

/// Shown by `systemd-inhibit --list` and the desktop's power settings.
const REASON: &str = "Playing music";

/// An active hold. Dropping it lets the computer sleep again.
pub type Hold = Box<dyn Send>;

type Acquire = Box<dyn FnMut() -> Result<Hold, String> + Send>;

/// Whether the computer should stay awake in `state`: while a song plays or is starting, not
/// when paused, stopped, finished or failed.
pub fn wants_awake(state: PlayerState) -> bool {
    matches!(state, PlayerState::Playing | PlayerState::Loading)
}

pub struct KeepAwake {
    acquire: Acquire,
    want: bool,
    hold: Option<Hold>,
    warned: bool,
}

impl KeepAwake {
    pub fn new(acquire: impl FnMut() -> Result<Hold, String> + Send + 'static) -> Self {
        Self {
            acquire: Box::new(acquire),
            want: false,
            hold: None,
            warned: false,
        }
    }

    /// Takes or drops the hold when `want` changes. A failed hold is tried again on the next
    /// change to `true`, not on every call.
    pub fn set(&mut self, want: bool) {
        if want == self.want {
            return;
        }
        self.want = want;
        if !want {
            self.hold = None;
            return;
        }
        match (self.acquire)() {
            Ok(hold) => self.hold = Some(hold),
            Err(e) if !self.warned => {
                self.warned = true;
                log::warn!("can't keep the computer awake during playback: {e}");
            }
            Err(e) => log::debug!("can't keep the computer awake during playback: {e}"),
        }
    }

    #[cfg(test)]
    pub fn held(&self) -> bool {
        self.hold.is_some()
    }
}

/// The real system hold, or a stand-in under `cargo test` so tests never take one.
#[cfg(not(test))]
const DEFAULT_ACQUIRE: fn() -> Result<Hold, String> = system_hold;
#[cfg(test)]
const DEFAULT_ACQUIRE: fn() -> Result<Hold, String> = || Ok(Box::new(()));

impl Default for KeepAwake {
    fn default() -> Self {
        Self::new(DEFAULT_ACQUIRE)
    }
}

/// Holds automatic sleep off. Never blocks the UI thread: the Linux hold talks to D-Bus on its
/// own thread, and Rune's guard does the same where it is used.
#[cfg_attr(test, allow(dead_code))]
pub fn system_hold() -> Result<Hold, String> {
    #[cfg(target_os = "linux")]
    let hold: Hold = Box::new(linux::hold()?);
    // macOS `PreventUserIdleSystemSleep` and Windows `ES_SYSTEM_REQUIRED` only stop idle sleep.
    #[cfg(not(target_os = "linux"))]
    let hold: Hold = Box::new(rune::KeepAwakeGuard::system(REASON).map_err(|e| e.to_string())?);
    Ok(hold)
}

/// Linux has no single "don't auto-suspend" switch, so this asks each service that runs an
/// idle suspend, the way Chromium and Firefox do for audio. It does not use Rune's guard: that
/// takes a logind `sleep` lock in `block` mode, which since systemd 257 also refuses the user's
/// own Suspend from the system menu.
///
/// 1. The desktop's power manager, first one that answers:
///    - `org.gnome.SessionManager.Inhibit` with the suspend flag. gnome-settings-daemon skips
///      its idle suspend while the session has a suspend inhibitor, and gnome-session mirrors
///      it to logind as a `block-weak` lock, which the user's own Suspend ignores. The idle
///      flag is not set, so the screen still blanks and locks.
///    - `org.freedesktop.PowerManagement.Inhibit` (KDE PowerDevil, Xfce): stops suspend
///      without keeping the screen on.
///    - `org.freedesktop.portal.Inhibit` with the suspend flag, for sandboxed builds.
/// 2. A logind `sleep` lock in `block-weak` mode, which stops logind's own `IdleAction` and
///    suspends asked for by other users, but not this user's Suspend or the lid switch.
///    systemd older than 257 refuses the mode; then this part is skipped.
#[cfg(target_os = "linux")]
#[cfg_attr(test, allow(dead_code))]
mod linux {
    use std::collections::HashMap;
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::{self, Receiver, Sender};
    use std::time::Duration;

    use zbus::blocking::{Connection, Proxy, connection};
    use zbus::zvariant::{OwnedFd, OwnedObjectPath, Value};

    /// `GsmInhibitorFlag` and portal `Inhibit` flag for suspending the computer.
    const INHIBIT_SUSPEND: u32 = 4;
    const APP: &str = "lyra";
    /// A stalled bus service must not hold up a release for long.
    const CALL_TIMEOUT: Duration = Duration::from_secs(5);

    /// Each [`Hold`] sends one `Take` when made and one `Release` when dropped.
    enum Msg {
        Take,
        Release,
    }

    /// Keeps the inhibitors until dropped.
    pub struct Hold {
        tx: Sender<Msg>,
    }

    impl Drop for Hold {
        fn drop(&mut self) {
            let _ = self.tx.send(Msg::Release);
        }
    }

    pub fn hold() -> Result<Hold, String> {
        let tx = worker().ok_or("could not start the keep-awake thread")?;
        tx.send(Msg::Take)
            .map_err(|_| "the keep-awake thread stopped".to_string())?;
        Ok(Hold { tx })
    }

    /// One thread for the whole process owns the bus connections. Play and pause only send
    /// it messages, so there is no thread or connection per song, and a burst of toggles is
    /// handled as its final state.
    fn worker() -> Option<Sender<Msg>> {
        static TX: OnceLock<Option<Sender<Msg>>> = OnceLock::new();
        TX.get_or_init(|| {
            let (tx, rx) = mpsc::channel();
            std::thread::Builder::new()
                .name("keep-awake".into())
                .spawn(move || run(&rx))
                .map_err(|e| log::warn!("keep-awake: could not spawn thread: {e}"))
                .ok()?;
            Some(tx)
        })
        .clone()
    }

    enum Desktop {
        Gnome(u32),
        PowerManagement(u32),
        Portal(OwnedObjectPath),
    }

    /// What is held right now. Both parts may be empty when nothing answered.
    struct Held {
        desktop: Option<Desktop>,
        /// The logind lock lasts while this descriptor is open.
        logind: Option<OwnedFd>,
    }

    /// Bus connections, made on first use and kept. A connection that answered nothing is
    /// dropped so the next hold connects again (the bus may have restarted).
    #[derive(Default)]
    struct Buses {
        session: Option<Connection>,
        system: Option<Connection>,
    }

    fn connect(
        builder: zbus::Result<connection::Builder<'static>>,
        bus: &str,
    ) -> Option<Connection> {
        builder
            .and_then(|b| b.method_timeout(CALL_TIMEOUT).build())
            .map_err(|e| log::debug!("keep-awake: no {bus} bus: {e}"))
            .ok()
    }

    fn run(rx: &Receiver<Msg>) {
        let mut buses = Buses::default();
        let mut holds = 0usize;
        let mut held: Option<Held> = None;
        while let Ok(msg) = rx.recv() {
            count(&mut holds, msg);
            loop {
                drain(rx, &mut holds);
                if holds > 0 && held.is_none() {
                    held = Some(take(&mut buses, rx, &mut holds));
                } else if holds == 0
                    && let Some(h) = held.take()
                {
                    release(&buses, h);
                } else {
                    break;
                }
            }
        }
        // Every Hold is gone and the process is ending: closing the connections and the
        // descriptor ends whatever is still held.
    }

    fn count(holds: &mut usize, msg: Msg) {
        match msg {
            Msg::Take => *holds += 1,
            Msg::Release => *holds = holds.saturating_sub(1),
        }
    }

    fn drain(rx: &Receiver<Msg>, holds: &mut usize) {
        while let Ok(msg) = rx.try_recv() {
            count(holds, msg);
        }
    }

    /// Asks the desktop first, then logind. A pause that arrives while the desktop answers
    /// skips logind; the caller then releases what was taken.
    fn take(buses: &mut Buses, rx: &Receiver<Msg>, holds: &mut usize) -> Held {
        static WARNED: AtomicBool = AtomicBool::new(false);
        if buses.session.is_none() {
            buses.session = connect(connection::Builder::session(), "session");
        }
        let desktop = buses.session.as_ref().and_then(inhibit_desktop);
        if desktop.is_none() {
            buses.session = None;
        }
        drain(rx, holds);
        let logind = if *holds > 0 {
            if buses.system.is_none() {
                buses.system = connect(connection::Builder::system(), "system");
            }
            let fd = buses.system.as_ref().and_then(inhibit_logind);
            if fd.is_none() {
                buses.system = None;
            }
            fd
        } else {
            None
        };
        if desktop.is_none()
            && logind.is_none()
            && *holds > 0
            && !WARNED.swap(true, Ordering::Relaxed)
        {
            log::warn!("can't keep the computer awake during playback: no power manager answered");
        }
        Held { desktop, logind }
    }

    fn release(buses: &Buses, held: Held) {
        if let (Some(conn), Some(desktop)) = (&buses.session, held.desktop)
            && let Err(e) = release_desktop(conn, desktop)
        {
            log::debug!("keep-awake: release failed: {e}");
        }
        drop(held.logind);
    }

    fn inhibit_desktop(conn: &Connection) -> Option<Desktop> {
        let gnome = || -> zbus::Result<Desktop> {
            let proxy = gnome_proxy(conn)?;
            let cookie = proxy.call("Inhibit", &(APP, 0u32, super::REASON, INHIBIT_SUSPEND))?;
            Ok(Desktop::Gnome(cookie))
        };
        let power = || -> zbus::Result<Desktop> {
            let proxy = power_proxy(conn)?;
            let cookie = proxy.call("Inhibit", &("Lyra", super::REASON))?;
            Ok(Desktop::PowerManagement(cookie))
        };
        let portal = || -> zbus::Result<Desktop> {
            let proxy = Proxy::new(
                conn,
                "org.freedesktop.portal.Desktop",
                "/org/freedesktop/portal/desktop",
                "org.freedesktop.portal.Inhibit",
            )?;
            let options = HashMap::from([("reason", Value::from(super::REASON))]);
            let handle = proxy.call("Inhibit", &("", INHIBIT_SUSPEND, options))?;
            Ok(Desktop::Portal(handle))
        };
        let tries: [(&str, &dyn Fn() -> zbus::Result<Desktop>); 3] = [
            ("org.gnome.SessionManager", &gnome),
            ("org.freedesktop.PowerManagement", &power),
            ("org.freedesktop.portal.Inhibit", &portal),
        ];
        for (name, inhibit) in tries {
            match inhibit() {
                Ok(desktop) => {
                    log::debug!("keep-awake: holding {name}");
                    return Some(desktop);
                }
                Err(e) => log::debug!("keep-awake: {name} unavailable: {e}"),
            }
        }
        None
    }

    fn release_desktop(conn: &Connection, desktop: Desktop) -> zbus::Result<()> {
        match desktop {
            Desktop::Gnome(cookie) => gnome_proxy(conn)?.call("Uninhibit", &(cookie,)),
            Desktop::PowerManagement(cookie) => power_proxy(conn)?.call("UnInhibit", &(cookie,)),
            Desktop::Portal(handle) => Proxy::new(
                conn,
                "org.freedesktop.portal.Desktop",
                handle,
                "org.freedesktop.portal.Request",
            )?
            .call("Close", &()),
        }
    }

    fn gnome_proxy(conn: &Connection) -> zbus::Result<Proxy<'static>> {
        Proxy::new(
            conn,
            "org.gnome.SessionManager",
            "/org/gnome/SessionManager",
            "org.gnome.SessionManager",
        )
    }

    fn power_proxy(conn: &Connection) -> zbus::Result<Proxy<'static>> {
        Proxy::new(
            conn,
            "org.freedesktop.PowerManagement",
            "/org/freedesktop/PowerManagement/Inhibit",
            "org.freedesktop.PowerManagement.Inhibit",
        )
    }

    /// The lock lasts while the returned descriptor is open.
    fn inhibit_logind(conn: &Connection) -> Option<OwnedFd> {
        let lock = || -> zbus::Result<OwnedFd> {
            let proxy = Proxy::new(
                conn,
                "org.freedesktop.login1",
                "/org/freedesktop/login1",
                "org.freedesktop.login1.Manager",
            )?;
            proxy.call("Inhibit", &("sleep", "Lyra", super::REASON, "block-weak"))
        };
        lock()
            .map_err(|e| log::debug!("keep-awake: logind block-weak sleep lock unavailable: {e}"))
            .ok()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    /// Counts live holds.
    struct Counted(Arc<AtomicUsize>);

    impl Drop for Counted {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }

    fn counting() -> (KeepAwake, Arc<AtomicUsize>, Arc<AtomicUsize>) {
        let live = Arc::new(AtomicUsize::new(0));
        let taken = Arc::new(AtomicUsize::new(0));
        let (l, t) = (live.clone(), taken.clone());
        let keep = KeepAwake::new(move || {
            l.fetch_add(1, Ordering::SeqCst);
            t.fetch_add(1, Ordering::SeqCst);
            Ok(Box::new(Counted(l.clone())) as Hold)
        });
        (keep, live, taken)
    }

    #[test]
    fn only_playing_and_loading_keep_awake() {
        assert!(wants_awake(PlayerState::Playing));
        assert!(wants_awake(PlayerState::Loading));
        for state in [
            PlayerState::Idle,
            PlayerState::Paused,
            PlayerState::Ended,
            PlayerState::Error,
        ] {
            assert!(!wants_awake(state), "{state:?}");
        }
    }

    #[test]
    fn playing_holds_and_pausing_releases() {
        let (mut keep, live, taken) = counting();
        keep.set(wants_awake(PlayerState::Playing));
        assert!(keep.held());
        assert_eq!(live.load(Ordering::SeqCst), 1);

        keep.set(wants_awake(PlayerState::Paused));
        assert!(!keep.held());
        assert_eq!(live.load(Ordering::SeqCst), 0);

        keep.set(wants_awake(PlayerState::Playing));
        keep.set(wants_awake(PlayerState::Ended));
        assert_eq!(live.load(Ordering::SeqCst), 0);
        assert_eq!(taken.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn repeated_playing_takes_one_hold() {
        let (mut keep, live, taken) = counting();
        keep.set(wants_awake(PlayerState::Loading));
        keep.set(wants_awake(PlayerState::Playing));
        keep.set(wants_awake(PlayerState::Playing));
        assert_eq!(taken.load(Ordering::SeqCst), 1);
        assert_eq!(live.load(Ordering::SeqCst), 1);
        drop(keep);
        assert_eq!(live.load(Ordering::SeqCst), 0, "dropping releases the hold");
    }

    #[test]
    fn a_failed_hold_is_retried_on_the_next_play() {
        let tries = Arc::new(AtomicUsize::new(0));
        let t = tries.clone();
        let mut keep = KeepAwake::new(move || {
            t.fetch_add(1, Ordering::SeqCst);
            Err("unsupported".to_owned())
        });
        keep.set(true);
        keep.set(true);
        assert!(!keep.held());
        assert_eq!(tries.load(Ordering::SeqCst), 1);
        keep.set(false);
        keep.set(true);
        assert_eq!(tries.load(Ordering::SeqCst), 2);
    }
}
