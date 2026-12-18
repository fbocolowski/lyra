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
    use std::io::{self, Write};
    use std::sync::{Mutex, Once};
    use std::time::Duration;

    use super::{Key, parse_key_bytes};

    struct SavedTerminal {
        termios: libc::termios,
        alt_screen: bool,
    }

    static SAVED: Mutex<Option<SavedTerminal>> = Mutex::new(None);
    static PANIC_HOOK: Once = Once::new();

    fn install_panic_hook() {
        PANIC_HOOK.call_once(|| {
            let prev = std::panic::take_hook();
            std::panic::set_hook(Box::new(move |info| {
                restore_terminal();
                prev(info);
            }));
        });
    }

    /// Restores the terminal to its original `termios` state and exits alternate screen.
    pub fn restore_terminal() {
        let saved = SAVED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        let Some(saved) = saved else {
            return;
        };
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

    /// RAII guard that enters raw mode and guarantees restoration on drop or panic.
    pub struct TerminalGuard {
        _private: (),
    }

    impl TerminalGuard {
        pub fn enter_raw(alt_screen: bool) -> io::Result<Self> {
            install_panic_hook();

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
                *slot = Some(SavedTerminal {
                    termios: orig,
                    alt_screen,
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

pub use unix::{KeyReader, TerminalGuard, restore_terminal, terminal_size};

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
}
