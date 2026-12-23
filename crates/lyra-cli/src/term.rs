//! Minimal raw-mode terminal management, ANSI key decoding, and panic-safe cleanup.

use std::io::{self, Write};

/// Decoded terminal key press.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Char(char),
    Enter,
    Backspace,
    Esc,
    Tab,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    CtrlC,
}

/// Decodes one key press from `buf`, returning `(key, bytes_consumed)`.
pub fn parse_key_bytes(buf: &[u8]) -> Option<(Key, usize)> {
    let &first = buf.first()?;
    match first {
        0x03 => Some((Key::CtrlC, 1)),
        b'\r' | b'\n' => Some((Key::Enter, 1)),
        0x7f | 0x08 => Some((Key::Backspace, 1)),
        b'\t' => Some((Key::Tab, 1)),
        0x1b => parse_escape_sequence(buf),
        b if b < 0x20 => None,
        _ => {
            let s = std::str::from_utf8(buf).ok().or_else(|| {
                // Accept leading valid UTF-8 prefix if trailing bytes are partial.
                for len in (1..=buf.len().min(4)).rev() {
                    if let Ok(valid) = std::str::from_utf8(&buf[..len]) {
                        return Some(valid);
                    }
                }
                None
            })?;
            let ch = s.chars().next()?;
            Some((Key::Char(ch), ch.len_utf8()))
        }
    }
}

fn parse_escape_sequence(buf: &[u8]) -> Option<(Key, usize)> {
    if buf.len() == 1 {
        return Some((Key::Esc, 1));
    }
    match buf[1] {
        b'[' => parse_csi(buf),
        b'O' if buf.len() >= 3 => {
            let key = match buf[2] {
                b'A' => Key::Up,
                b'B' => Key::Down,
                b'C' => Key::Right,
                b'D' => Key::Left,
                b'H' => Key::Home,
                b'F' => Key::End,
                _ => return Some((Key::Esc, 1)),
            };
            Some((key, 3))
        }
        _ => Some((Key::Esc, 1)),
    }
}

fn parse_csi(buf: &[u8]) -> Option<(Key, usize)> {
    if buf.len() < 3 {
        return Some((Key::Esc, 1));
    }
    match buf[2] {
        b'A' => Some((Key::Up, 3)),
        b'B' => Some((Key::Down, 3)),
        b'C' => Some((Key::Right, 3)),
        b'D' => Some((Key::Left, 3)),
        b'H' => Some((Key::Home, 3)),
        b'F' => Some((Key::End, 3)),
        b'1' | b'4' | b'5' | b'6' | b'7' | b'8' if buf.len() >= 4 && buf[3] == b'~' => {
            let key = match buf[2] {
                b'1' | b'7' => Key::Home,
                b'4' | b'8' => Key::End,
                b'5' => Key::PageUp,
                b'6' => Key::PageDown,
                _ => return Some((Key::Esc, 1)),
            };
            Some((key, 4))
        }
        _ => {
            // Skip unknown CSI sequence up to final byte (0x40..=0x7E).
            let end = buf[2..]
                .iter()
                .position(|&b| (0x40..=0x7e).contains(&b))
                .map(|idx| idx + 3)
                .unwrap_or(buf.len());
            Some((Key::Esc, end))
        }
    }
}

#[cfg(unix)]
mod unix {
    use std::cell::UnsafeCell;
    use std::fs::{File, OpenOptions};
    use std::io::{self, IsTerminal, Write};
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::fs::OpenOptionsExt;
    use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
    use std::sync::{Mutex, Once};
    use std::time::Duration;

    use super::{Key, parse_key_bytes};

    struct SavedTerminal {
        termios: libc::termios,
        alt_screen: bool,
        /// The terminal's stderr while it is redirected to the log.
        stderr: Option<OwnedFd>,
        prev_sigterm: Option<libc::sigaction>,
        prev_sigint: Option<libc::sigaction>,
    }

    struct RawSavedSlot(UnsafeCell<(libc::termios, bool)>);

    // SAFETY: Access is serialized by `SAVED` on the normal path and synchronized with
    // `RAW_SAVED_READY` (Release write before installing handlers; AcqRel swap on restore).
    unsafe impl Sync for RawSavedSlot {}

    static SAVED: Mutex<Option<SavedTerminal>> = Mutex::new(None);
    static RAW_SAVED: RawSavedSlot =
        RawSavedSlot(UnsafeCell::new((unsafe { std::mem::zeroed() }, false)));
    static RAW_SAVED_READY: AtomicBool = AtomicBool::new(false);
    static TERMINATION_SIGNAL: AtomicI32 = AtomicI32::new(0);
    static PANIC_HOOK: Once = Once::new();

    /// Returns the signal number (`SIGTERM`/`SIGINT`) if a termination signal was caught.
    pub fn termination_signal() -> Option<i32> {
        let sig = TERMINATION_SIGNAL.load(Ordering::Acquire);
        (sig != 0).then_some(sig)
    }

    /// Async-signal-safe emergency restore used only if a second termination signal arrives
    /// before the event loop exits cleanly.
    unsafe fn emergency_restore_from_signal() {
        if !RAW_SAVED_READY.swap(false, Ordering::AcqRel) {
            return;
        }
        // SAFETY: `RAW_SAVED_READY` was published with Release after writing `RAW_SAVED`, and
        // winning the AcqRel swap grants exclusive read access before any future write.
        let (termios, alt_screen) = unsafe { *RAW_SAVED.0.get() };
        let seq: &[u8] = if alt_screen {
            b"\x1b[0m\x1b[?25h\x1b[?1049l"
        } else {
            b"\x1b[0m\x1b[?25h"
        };
        // SAFETY: `libc::write` and `libc::tcsetattr` are POSIX async-signal-safe.
        unsafe {
            let _ = libc::write(libc::STDOUT_FILENO, seq.as_ptr().cast(), seq.len());
            let _ = libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &termios);
        }
    }

    extern "C" fn on_termination_signal(sig: libc::c_int) {
        // First signal: record flag so poll() wakes with EINTR and the main loop exits cleanly.
        // Second signal: restore raw mode immediately (async-signal-safe) and terminate via SIG_DFL.
        let prev = TERMINATION_SIGNAL.swap(sig, Ordering::SeqCst);
        if prev != 0 {
            // SAFETY: only async-signal-safe POSIX functions are invoked below.
            unsafe {
                emergency_restore_from_signal();
                let _ = libc::signal(sig, libc::SIG_DFL);
                let _ = libc::raise(sig);
            }
        }
    }

    fn install_signal_handler(sig: libc::c_int) -> Option<libc::sigaction> {
        // SAFETY: `sigaction` struct is zero-initialized and populated with a valid C handler
        // without `SA_RESTART` so blocking `poll()` wakes immediately with `EINTR`.
        unsafe {
            let mut sa: libc::sigaction = std::mem::zeroed();
            sa.sa_sigaction = on_termination_signal as *const () as usize;
            libc::sigemptyset(&mut sa.sa_mask);
            sa.sa_flags = 0;
            let mut prev: libc::sigaction = std::mem::zeroed();
            if libc::sigaction(sig, &sa, &mut prev) == 0 {
                Some(prev)
            } else {
                None
            }
        }
    }

    fn restore_signal_handler(sig: libc::c_int, prev: Option<libc::sigaction>) {
        if let Some(old) = prev {
            // SAFETY: `old` was returned by a prior successful `libc::sigaction` call.
            unsafe {
                let _ = libc::sigaction(sig, &old, std::ptr::null_mut());
            }
        }
    }

    /// `~/.local/state/lyra/lyra-cli.log`, started over by each full-screen run.
    fn open_log() -> io::Result<File> {
        let dir = dirs::state_dir()
            .ok_or(io::ErrorKind::NotFound)?
            .join("lyra");
        std::fs::create_dir_all(&dir)?;
        OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(dir.join("lyra-cli.log"))
    }

    /// Points stderr at the log so that warnings, and what Apple's libraries print, do not land
    /// in the middle of the screen. Returns the terminal's stderr, or `None` when stderr is
    /// already going somewhere else.
    fn redirect_stderr() -> Option<OwnedFd> {
        if !io::stderr().is_terminal() {
            return None;
        }
        let log = open_log().or_else(|_| File::options().write(true).open("/dev/null"));
        let log = log.ok()?;
        // SAFETY: duplicates an open descriptor; the result is checked and owned here.
        unsafe {
            let saved = libc::fcntl(libc::STDERR_FILENO, libc::F_DUPFD_CLOEXEC, 3);
            if saved < 0 {
                return None;
            }
            let saved = OwnedFd::from_raw_fd(saved);
            (libc::dup2(log.as_raw_fd(), libc::STDERR_FILENO) >= 0).then_some(saved)
        }
    }

    fn restore_stderr(saved: Option<&OwnedFd>) {
        if let Some(saved) = saved {
            // SAFETY: both descriptors are open.
            unsafe {
                libc::dup2(saved.as_raw_fd(), libc::STDERR_FILENO);
            }
        }
    }

    fn install_panic_hook() {
        PANIC_HOOK.call_once(|| {
            let prev = std::panic::take_hook();
            std::panic::set_hook(Box::new(move |info| {
                restore_terminal();
                prev(info);
            }));
        });
    }

    /// Restores the terminal to its original `termios` state, exits alternate screen, and
    /// restores prior `SIGTERM`/`SIGINT` handlers.
    pub fn restore_terminal() {
        let saved = SAVED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        let Some(saved) = saved else {
            return;
        };
        restore_stderr(saved.stderr.as_ref());
        restore_signal_handler(libc::SIGTERM, saved.prev_sigterm);
        restore_signal_handler(libc::SIGINT, saved.prev_sigint);
        if !RAW_SAVED_READY.swap(false, Ordering::AcqRel) {
            // Emergency signal path already restored termios & stdout.
            return;
        }
        let mut stdout = io::stdout();
        let _ = write!(stdout, "\x1b[0m\x1b[?25h");
        if saved.alt_screen {
            let _ = write!(stdout, "\x1b[?1049l");
        }
        let _ = stdout.flush();
        // SAFETY: `saved.termios` came directly from `tcgetattr(STDIN_FILENO)`.
        unsafe {
            libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &saved.termios);
        }
    }

    /// RAII guard that enters raw mode and guarantees restoration on drop, panic, or `SIGTERM`.
    pub struct TerminalGuard {
        _private: (),
    }

    impl TerminalGuard {
        pub fn enter_raw(alt_screen: bool) -> io::Result<Self> {
            install_panic_hook();
            TERMINATION_SIGNAL.store(0, Ordering::Release);

            // SAFETY: `termios` is initialized by `tcgetattr` before any reads.
            let orig = unsafe {
                let mut t: libc::termios = std::mem::zeroed();
                if libc::tcgetattr(libc::STDIN_FILENO, &mut t) != 0 {
                    return Err(io::Error::last_os_error());
                }
                t
            };

            let mut raw = orig;
            raw.c_iflag &= !(libc::IXON | libc::ICRNL | libc::BRKINT | libc::INPCK | libc::ISTRIP);
            raw.c_cflag |= libc::CS8;
            raw.c_lflag &= !(libc::ECHO | libc::ICANON | libc::IEXTEN | libc::ISIG);
            raw.c_cc[libc::VMIN] = 0;
            raw.c_cc[libc::VTIME] = 0;

            {
                let mut slot = SAVED
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                // Publish saved termios before installing signal handlers.
                RAW_SAVED_READY.store(false, Ordering::Release);
                // SAFETY: `RAW_SAVED_READY` is false and `SAVED` mutex is held, so no signal
                // handler or concurrent caller can read `RAW_SAVED`.
                unsafe {
                    *RAW_SAVED.0.get() = (orig, alt_screen);
                }
                RAW_SAVED_READY.store(true, Ordering::Release);
                let prev_sigterm = install_signal_handler(libc::SIGTERM);
                let prev_sigint = install_signal_handler(libc::SIGINT);
                *slot = Some(SavedTerminal {
                    termios: orig,
                    alt_screen,
                    stderr: alt_screen.then(redirect_stderr).flatten(),
                    prev_sigterm,
                    prev_sigint,
                });
            }

            // SAFETY: `raw` is a valid modified copy of `orig`.
            let rc = unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &raw) };
            if rc != 0 {
                let err = io::Error::last_os_error();
                restore_terminal();
                return Err(err);
            }

            let mut stdout = io::stdout();
            if alt_screen {
                write!(stdout, "\x1b[?1049h\x1b[?25l\x1b[2J\x1b[H")?;
            } else {
                write!(stdout, "\x1b[?25l")?;
            }
            stdout.flush()?;

            Ok(Self { _private: () })
        }
    }

    #[cfg(test)]
    pub(super) fn test_sigterm_flag_roundtrip() {
        TERMINATION_SIGNAL.store(0, Ordering::Release);
        let prev = install_signal_handler(libc::SIGTERM);
        assert!(prev.is_some(), "expected sigaction(SIGTERM) to succeed");
        assert_eq!(termination_signal(), None);
        // SAFETY: `on_termination_signal` is installed for SIGTERM and only sets an atomic flag.
        let rc = unsafe { libc::raise(libc::SIGTERM) };
        assert_eq!(rc, 0);
        assert_eq!(termination_signal(), Some(libc::SIGTERM));
        restore_signal_handler(libc::SIGTERM, prev);
        TERMINATION_SIGNAL.store(0, Ordering::Release);
    }

    impl Drop for TerminalGuard {
        fn drop(&mut self) {
            restore_terminal();
        }
    }

    /// Queries the current terminal `(cols, rows)` with a safe `(80, 24)` fallback.
    pub fn terminal_size() -> (usize, usize) {
        // SAFETY: `winsize` is POD filled by `TIOCGWINSZ` ioctl on stdout.
        unsafe {
            let mut ws: libc::winsize = std::mem::zeroed();
            if libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, &mut ws) == 0
                && ws.ws_col > 0
                && ws.ws_row > 0
            {
                return (usize::from(ws.ws_col), usize::from(ws.ws_row));
            }
        }
        (80, 24)
    }

    /// Buffered stdin key reader that preserves rapid multi-byte / pasted input.
    #[derive(Default)]
    pub struct KeyReader {
        pending: Vec<u8>,
    }

    impl KeyReader {
        pub fn new() -> Self {
            Self::default()
        }

        /// Waits up to `timeout` for a single key press from stdin.
        pub fn read_timeout(&mut self, timeout: Duration) -> io::Result<Option<Key>> {
            if let Some(key) = self.pop_pending() {
                return Ok(Some(key));
            }
            let timeout_ms = i32::try_from(timeout.as_millis()).unwrap_or(i32::MAX);
            let mut pfd = libc::pollfd {
                fd: libc::STDIN_FILENO,
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: single valid `pollfd` on `STDIN_FILENO`.
            let ready = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
            if ready < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    return Ok(None);
                }
                return Err(err);
            }
            if ready == 0 || (pfd.revents & libc::POLLIN) == 0 {
                return Ok(None);
            }

            let mut buf = [0u8; 32];
            // SAFETY: reading at most `buf.len()` bytes into stack buffer from `STDIN_FILENO`.
            let n = unsafe { libc::read(libc::STDIN_FILENO, buf.as_mut_ptr().cast(), buf.len()) };
            if n <= 0 {
                return Ok(None);
            }
            self.pending.extend_from_slice(&buf[..n as usize]);
            Ok(self.pop_pending())
        }

        fn pop_pending(&mut self) -> Option<Key> {
            while !self.pending.is_empty() {
                if let Some((key, consumed)) = parse_key_bytes(&self.pending) {
                    self.pending.drain(..consumed);
                    return Some(key);
                }
                self.pending.remove(0);
            }
            None
        }
    }
}

#[cfg(not(unix))]
mod unix {
    use std::io;
    use std::time::Duration;

    use super::Key;

    pub fn restore_terminal() {}

    pub fn termination_signal() -> Option<i32> {
        None
    }

    pub struct TerminalGuard;

    impl TerminalGuard {
        pub fn enter_raw(_alt_screen: bool) -> io::Result<Self> {
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "raw terminal mode requires Unix",
            ))
        }
    }

    pub fn terminal_size() -> (usize, usize) {
        (80, 24)
    }

    #[derive(Default)]
    pub struct KeyReader;

    impl KeyReader {
        pub fn new() -> Self {
            Self
        }

        pub fn read_timeout(&mut self, timeout: Duration) -> io::Result<Option<Key>> {
            std::thread::sleep(timeout);
            Ok(None)
        }
    }
}

pub use unix::{KeyReader, TerminalGuard, restore_terminal, terminal_size, termination_signal};

/// Writes a full rendered frame to stdout atomically.
pub fn write_frame(frame: &str) -> io::Result<()> {
    let mut stdout = io::stdout().lock();
    stdout.write_all(frame.as_bytes())?;
    stdout.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_ascii_utf8_control_and_csi_escape_keys() {
        assert_eq!(parse_key_bytes(b"j"), Some((Key::Char('j'), 1)));
        assert_eq!(parse_key_bytes("é".as_bytes()), Some((Key::Char('é'), 2)));
        assert_eq!(parse_key_bytes(b"\r"), Some((Key::Enter, 1)));
        assert_eq!(parse_key_bytes(b"\x7f"), Some((Key::Backspace, 1)));
        assert_eq!(parse_key_bytes(b"\x03"), Some((Key::CtrlC, 1)));
        assert_eq!(parse_key_bytes(b"\x1b"), Some((Key::Esc, 1)));
        assert_eq!(parse_key_bytes(b"\x1b[A"), Some((Key::Up, 3)));
        assert_eq!(parse_key_bytes(b"\x1b[B"), Some((Key::Down, 3)));
        assert_eq!(parse_key_bytes(b"\x1b[C"), Some((Key::Right, 3)));
        assert_eq!(parse_key_bytes(b"\x1b[D"), Some((Key::Left, 3)));
        assert_eq!(parse_key_bytes(b"\x1b[5~"), Some((Key::PageUp, 4)));
        assert_eq!(parse_key_bytes(b"\x1b[6~"), Some((Key::PageDown, 4)));
        assert_eq!(parse_key_bytes(b"\x1bOH"), Some((Key::Home, 3)));
        assert_eq!(parse_key_bytes(b"\x1bOF"), Some((Key::End, 3)));
    }

    #[cfg(unix)]
    #[test]
    fn sigterm_handler_records_signal_in_isolated_process() {
        if std::env::var_os("LYRA_CLI_VERIFY_SIGTERM").is_some() {
            unix::test_sigterm_flag_roundtrip();
            return;
        }
        let exe = std::env::current_exe().expect("current_exe");
        let out = std::process::Command::new(exe)
            .args([
                "--exact",
                "term::tests::sigterm_handler_records_signal_in_isolated_process",
                "--nocapture",
            ])
            .env("LYRA_CLI_VERIFY_SIGTERM", "1")
            .output()
            .expect("spawn sigterm child test");
        assert!(
            out.status.success(),
            "sigterm child failed: stdout={} stderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
}
