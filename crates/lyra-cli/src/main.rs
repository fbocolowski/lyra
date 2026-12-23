//! `lyra-cli` — Command-line controller, headless player, and terminal UI for Lyra.

mod cli;
mod creds;
mod format;
mod remote;
mod standalone;
mod term;
mod tui;

use std::io::{self, IsTerminal, Write};
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::path::Path;

use cli::{CliAction, Command, GlobalOptions, ModeOverride};
use standalone::Standalone;

/// Writes `text` to `writer`, treating `BrokenPipe` (e.g. piping into `head`) as a clean no-op.
fn write_ignoring_broken_pipe(writer: &mut impl Write, text: &str) -> io::Result<()> {
    match writer
        .write_all(text.as_bytes())
        .and_then(|()| writer.flush())
    {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        Err(err) => Err(err),
    }
}

/// Writes `text` to stdout while treating `BrokenPipe` (e.g. piping into `head`) as a clean exit.
fn write_stdout(text: &str) {
    let mut out = io::stdout().lock();
    if let Err(err) = write_ignoring_broken_pipe(&mut out, text) {
        eprintln!("lyra-cli: stdout error: {err}");
    }
}

fn write_stdout_line(text: &str) {
    let mut out = io::stdout().lock();
    if let Err(err) = write_ignoring_broken_pipe(&mut out, &format!("{text}\n")) {
        eprintln!("lyra-cli: stdout error: {err}");
    }
}

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn")).init();

    let action = match cli::parse_args(std::env::args().skip(1)) {
        Ok(action) => action,
        Err(err) => {
            eprintln!("lyra-cli: {err}");
            std::process::exit(2);
        }
    };

    let (code, native_playback_started) = match action {
        CliAction::Help => {
            write_stdout_line(cli::help_text());
            (0, false)
        }
        CliAction::Version => {
            write_stdout_line(&cli::version_string());
            (0, false)
        }
        CliAction::Run { opts, command } => dispatch(opts, command),
    };

    term::restore_terminal();

    let code = if code == 0 {
        term::termination_signal().map_or(0, |sig| 128 + sig)
    } else {
        code
    };

    // Once FairPlay has initialized inside NativePlayback, its Android libraries cannot run
    // standard exit handlers cleanly. Exit via `lyra_player::exit` to avoid hangs.
    #[cfg(feature = "real")]
    if native_playback_started {
        lyra_player::exit(code);
    }
    #[cfg(not(feature = "real"))]
    let _ = native_playback_started;

    if code != 0 {
        std::process::exit(code);
    }
}

fn dispatch(opts: GlobalOptions, command: Command) -> (i32, bool) {
    let command = match command {
        Command::Default => {
            if io::stdout().is_terminal() {
                Command::Tui
            } else if started_as_lyra_without_a_terminal() {
                return (open_desktop_app(), false);
            } else {
                write_stdout_line(cli::help_text());
                return (0, false);
            }
        }
        other => other,
    };

    match command {
        Command::Tui => run_tui_command(opts),
        Command::Search { .. }
        | Command::Library { .. }
        | Command::Album { .. }
        | Command::Playlist { .. }
        | Command::Artist { .. }
        | Command::Lyrics { .. } => {
            if opts.mode == ModeOverride::Remote {
                eprintln!(
                    "lyra-cli: catalog commands cannot be forced with `--remote`; omit `--remote` to query Apple Music directly"
                );
                return (1, false);
            }
            let runner = Standalone::new(opts.mock);
            match runner.run_catalog_command(&command, opts.json) {
                Ok(out) => {
                    write_stdout(&out);
                    (0, runner.native_playback_started())
                }
                Err(err) => {
                    eprintln!("lyra-cli: {err}");
                    (1, runner.native_playback_started())
                }
            }
        }
        Command::Play { ref target } => run_play_command(opts, target.as_deref()),
        Command::Pause
        | Command::Toggle
        | Command::Next
        | Command::Prev
        | Command::Stop
        | Command::Seek(_)
        | Command::Vol(_)
        | Command::Status
        | Command::Queue => run_transport_command(opts, &command),
        Command::Default => unreachable!(),
    }
}

/// Whether `lyra` was started by a launcher, a key binding or autostart rather than typed in a
/// terminal. `lyra` used to be the desktop app, and those still mean the window.
fn started_as_lyra_without_a_terminal() -> bool {
    let typed = io::stdin().is_terminal() || io::stderr().is_terminal();
    !typed && std::env::args_os().next().is_some_and(is_lyra)
}

fn is_lyra(program: std::ffi::OsString) -> bool {
    Path::new(&program).file_name() == Some("lyra".as_ref())
}

/// Replaces this process with the desktop app, which is installed beside it.
fn open_desktop_app() -> i32 {
    let opened = std::env::current_exe().and_then(|exe| {
        let mut app = std::process::Command::new(exe.with_file_name("lyra"));
        #[cfg(unix)]
        return Err(app.exec());
        #[cfg(not(unix))]
        app.spawn().map(drop)
    });
    report(opened.map_err(|e| format!("cannot open the Lyra window: {e}")))
}

fn run_play_command(opts: GlobalOptions, target: Option<&str>) -> (i32, bool) {
    let use_remote = match opts.mode {
        ModeOverride::Remote => true,
        ModeOverride::Standalone => false,
        ModeOverride::Auto => !opts.mock && remote::is_gui_running(),
    };

    if use_remote {
        let cmd = Command::Play {
            target: target.map(str::to_string),
        };
        let catalog = target.map(|_| Standalone::new(false).catalog());
        return match remote::RemoteClient::connect().and_then(|client| {
            remote::run_remote_command(&client, catalog.as_deref(), &cmd, opts.json)
        }) {
            Ok(out) => {
                write_stdout(&out);
                (0, false)
            }
            Err(err) => {
                eprintln!("lyra-cli: {err}");
                (1, false)
            }
        };
    }

    let Some(id) = target else {
        eprintln!(
            "lyra-cli: `play` requires a track, album, or playlist ID in standalone mode \
             (or start the Lyra GUI to resume over D-Bus)"
        );
        return (1, false);
    };

    let mut runner = Standalone::new(opts.mock);
    match runner.play_target(id, opts.json) {
        Ok(out) => {
            write_stdout(&out);
            (0, runner.native_playback_started())
        }
        Err(err) => {
            eprintln!("lyra-cli: {err}");
            (1, runner.native_playback_started())
        }
    }
}

fn run_transport_command(opts: GlobalOptions, command: &Command) -> (i32, bool) {
    if opts.mode == ModeOverride::Standalone || opts.mock {
        eprintln!(
            "lyra-cli: transport commands (`status`, `queue`, `pause`, `seek`, `vol`, …) control a running Lyra GUI over D-Bus. \
             Start Lyra, or use `lyra-cli play <id>` / `lyra-cli tui` for standalone playback."
        );
        return (1, false);
    }

    match remote::RemoteClient::connect()
        .and_then(|client| remote::run_remote_command(&client, None, command, opts.json))
    {
        Ok(out) => {
            write_stdout(&out);
            (0, false)
        }
        Err(err) => {
            eprintln!("lyra-cli: {err}");
            (1, false)
        }
    }
}

fn run_tui_command(opts: GlobalOptions) -> (i32, bool) {
    let use_remote = match opts.mode {
        ModeOverride::Remote => true,
        ModeOverride::Standalone => false,
        ModeOverride::Auto => !opts.mock && remote::is_gui_running(),
    };

    if use_remote {
        let result = remote::RemoteClient::connect().and_then(|client| {
            let terminal = enter_tui()?;
            let catalog = Standalone::new(false).catalog();
            tui::run_tui(
                &terminal,
                Box::new(tui::RemoteTuiBackend::new(client, catalog)),
            )
        });
        return (report(result), false);
    }

    let mut runner = Standalone::new(opts.mock);
    // The full screen opens first: the player's libraries print to the terminal as they start.
    let result = enter_tui().and_then(|terminal| {
        let playback = runner.ensure_playback()?;
        let backend = tui::StandaloneTuiBackend::new(
            runner.catalog(),
            playback,
            runner.audio_defaults(),
            runner.is_mock(),
        );
        tui::run_tui(&terminal, Box::new(backend))
    });
    (report(result), runner.native_playback_started())
}

fn enter_tui() -> Result<term::TerminalGuard, String> {
    let terminal = term::TerminalGuard::enter_raw(true)
        .map_err(|e| format!("failed to enter terminal UI raw mode: {e}"))?;
    let _ = term::write_frame("  Starting Lyra…");
    Ok(terminal)
}

/// Prints a failure and returns the exit code.
fn report(result: Result<(), String>) -> i32 {
    match result {
        Ok(()) => 0,
        Err(err) => {
            eprintln!("lyra-cli: {err}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct BrokenPipeWriter;

    impl Write for BrokenPipeWriter {
        fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
            Err(io::Error::new(io::ErrorKind::BrokenPipe, "broken pipe"))
        }
        fn flush(&mut self) -> io::Result<()> {
            Err(io::Error::new(io::ErrorKind::BrokenPipe, "broken pipe"))
        }
    }

    #[test]
    fn only_the_lyra_command_stands_in_for_the_desktop_app() {
        assert!(is_lyra("lyra".into()));
        assert!(is_lyra("/home/me/.local/bin/lyra".into()));
        assert!(!is_lyra("lyra-cli".into()));
        assert!(!is_lyra("/usr/bin/lyra-cli".into()));
    }

    #[test]
    fn write_ignoring_broken_pipe_swallows_epipe_without_panicking() {
        let mut w = BrokenPipeWriter;
        assert!(write_ignoring_broken_pipe(&mut w, "queue output\n").is_ok());
    }
}
