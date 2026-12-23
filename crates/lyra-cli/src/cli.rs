//! Zero-dependency CLI argument, subcommand, seek timestamp, and volume parsers.

use std::fmt;

/// Mode override requested on the command line.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ModeOverride {
    #[default]
    Auto,
    Remote,
    Standalone,
}

/// Global options applicable across subcommands.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GlobalOptions {
    pub mode: ModeOverride,
    pub mock: bool,
    pub json: bool,
}

/// Parsed command-line action.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CliAction {
    Help,
    Version,
    Run {
        opts: GlobalOptions,
        command: Command,
    },
}

/// Filter for `lyra-cli search --type <kind>`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SearchType {
    #[default]
    All,
    Songs,
    Albums,
    Artists,
    Playlists,
}

impl SearchType {
    pub fn parse(raw: &str) -> Result<Self, CliError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "all" => Ok(Self::All),
            "songs" | "song" | "tracks" | "track" => Ok(Self::Songs),
            "albums" | "album" => Ok(Self::Albums),
            "artists" | "artist" => Ok(Self::Artists),
            "playlists" | "playlist" => Ok(Self::Playlists),
            other => Err(CliError::new(format!(
                "invalid search type `{other}`; expected songs, albums, artists, playlists, or all"
            ))),
        }
    }
}

/// Category for `lyra-cli library [category]`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LibraryCategory {
    #[default]
    Songs,
    Albums,
    Artists,
    Playlists,
    Favorites,
}

impl LibraryCategory {
    pub fn parse(raw: &str) -> Result<Self, CliError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "songs" | "song" => Ok(Self::Songs),
            "albums" | "album" => Ok(Self::Albums),
            "artists" | "artist" => Ok(Self::Artists),
            "playlists" | "playlist" => Ok(Self::Playlists),
            "favorites" | "favourites" | "fav" | "favs" => Ok(Self::Favorites),
            other => Err(CliError::new(format!(
                "invalid library category `{other}`; expected songs, albums, artists, playlists, or favorites"
            ))),
        }
    }
}

/// Parsed seek target (`+10s`, `-10s`, `1:30`, `90`, `500ms`, etc.).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SeekTarget {
    RelativeMs(i64),
    AbsoluteMs(u64),
}

/// Parsed volume target (`vol`, `vol 75`, `vol +5`, `vol -5`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VolumeTarget {
    Get,
    Set(u8),
    Delta(i16),
}

/// Subcommand parsed from CLI arguments.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    /// No subcommand provided: launch TUI when stdout is a TTY, else print help.
    Default,
    Tui,
    Play {
        target: Option<String>,
    },
    Pause,
    Toggle,
    Next,
    Prev,
    Stop,
    Seek(SeekTarget),
    Vol(VolumeTarget),
    Status,
    Queue,
    Search {
        query: String,
        kind: SearchType,
        limit: usize,
    },
    Library {
        category: LibraryCategory,
    },
    Album {
        id: String,
    },
    Playlist {
        id: String,
    },
    Artist {
        id: String,
    },
    Lyrics {
        track_id: String,
    },
}

/// User-facing CLI parsing error.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CliError {
    pub message: String,
}

impl CliError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for CliError {}

pub const DEFAULT_SEARCH_LIMIT: usize = 10;

pub fn version_string() -> String {
    format!("lyra-cli {}", env!("CARGO_PKG_VERSION"))
}

pub fn help_text() -> &'static str {
    "\
lyra-cli — Command-line controller, headless player, and terminal UI for Lyra

USAGE:
    lyra [OPTIONS] [COMMAND]        (`lyra-cli` is the same command)
    lyra-desktop                    Open the Lyra window

MODE & OUTPUT OPTIONS:
    --remote              Control a running Lyra GUI over session D-Bus
    --standalone          Run headlessly without connecting to the Lyra GUI (Beta)
    --mock                Use offline mock catalog and playback (implies standalone)
    --json                Output structured JSON where supported
    -h, --help            Print this help message
    -V, --version         Print version information

PLAYBACK COMMANDS (remote when Lyra GUI is running; standalone `play <id>` is Beta):
    play [id]             Resume playback (remote) or play track/album/playlist ID
    pause                 Pause playback
    toggle                Toggle play/pause
    next                  Skip to next track
    prev                  Skip to previous track
    stop                  Stop playback
    seek <target>         Seek by +10s, -10s, mm:ss, h:mm:ss, or seconds
    vol [0-100|+5|-5]     Show or adjust volume (0-100 or relative +/- delta)
    status                Show current playback status and stream quality
    queue                 Show current and upcoming queue tracks

CATALOG & LIBRARY COMMANDS (work offline with --mock or via saved Apple Music credentials):
    search <query> [--type songs|albums|artists|playlists] [--limit N]
                          Search Apple Music catalog
    library [songs|albums|artists|playlists|favorites]
                          Browse your Apple Music library (default: songs)
    album <id>            Show album details and tracklist
    playlist <id>         Show playlist details and tracklist
    artist <id>           Show artist details, top songs, and albums
    lyrics <track-id>     Display song lyrics

INTERACTIVE TERMINAL UI (Beta):
    tui                   Launch full-terminal browser & player (Beta; default on a TTY)

TUI & HEADLESS PLAYER KEYS:
    /                     Search           1-4  Songs / Albums / Playlists / Favorites
    5                     Queue            Enter  Open album/playlist or play track
    j/k or Up/Down        Navigate         Esc/Backspace  Go back
    Space                 Play/Pause       n/p  Next / Previous track
    Left/Right            Seek -/+ 10s     +/-  Volume +/- 5%
    q or Ctrl-C           Quit"
}

/// Parses CLI arguments (excluding `argv[0]`).
pub fn parse_args<I, S>(args: I) -> Result<CliAction, CliError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let raw: Vec<String> = args.into_iter().map(|s| s.as_ref().to_string()).collect();

    let mut opts = GlobalOptions::default();
    let mut saw_remote = false;
    let mut saw_standalone = false;
    let mut positional: Vec<String> = Vec::new();
    let mut search_type: Option<SearchType> = None;
    let mut search_limit: Option<usize> = None;
    let mut passthrough = false;

    let mut i = 0;
    while i < raw.len() {
        let arg = raw[i].as_str();
        if passthrough {
            positional.push(arg.to_string());
            i += 1;
            continue;
        }
        match arg {
            "--" => {
                passthrough = true;
                i += 1;
            }
            "-h" | "--help" => return Ok(CliAction::Help),
            "-V" | "--version" => return Ok(CliAction::Version),
            "--remote" => {
                saw_remote = true;
                i += 1;
            }
            "--standalone" => {
                saw_standalone = true;
                i += 1;
            }
            "--mock" => {
                opts.mock = true;
                i += 1;
            }
            "--json" => {
                opts.json = true;
                i += 1;
            }
            "--type" => {
                let val = raw
                    .get(i + 1)
                    .ok_or_else(|| CliError::new("`--type` requires a value"))?;
                search_type = Some(SearchType::parse(val)?);
                i += 2;
            }
            "--limit" => {
                let val = raw
                    .get(i + 1)
                    .ok_or_else(|| CliError::new("`--limit` requires a positive integer"))?;
                search_limit = Some(parse_limit(val)?);
                i += 2;
            }
            _ if arg.starts_with("--type=") => {
                search_type = Some(SearchType::parse(&arg["--type=".len()..])?);
                i += 1;
            }
            _ if arg.starts_with("--limit=") => {
                search_limit = Some(parse_limit(&arg["--limit=".len()..])?);
                i += 1;
            }
            _ if looks_like_negative_number_arg(arg) => {
                positional.push(arg.to_string());
                i += 1;
            }
            _ if arg.starts_with('-') && arg.len() > 1 => {
                return Err(CliError::new(format!(
                    "unknown option `{arg}` (run `lyra-cli --help` for usage)"
                )));
            }
            _ => {
                positional.push(arg.to_string());
                i += 1;
            }
        }
    }

    if saw_remote && saw_standalone {
        return Err(CliError::new(
            "cannot combine `--remote` and `--standalone`",
        ));
    }
    if saw_remote && opts.mock {
        return Err(CliError::new("cannot combine `--remote` and `--mock`"));
    }
    opts.mode = if saw_remote {
        ModeOverride::Remote
    } else if saw_standalone || opts.mock {
        ModeOverride::Standalone
    } else {
        ModeOverride::Auto
    };

    let Some((cmd_name, rest)) = positional.split_first() else {
        if search_type.is_some() || search_limit.is_some() {
            return Err(CliError::new(
                "`--type` and `--limit` can only be used with `search`",
            ));
        }
        return Ok(CliAction::Run {
            opts,
            command: Command::Default,
        });
    };

    let is_search = cmd_name == "search";
    if !is_search && (search_type.is_some() || search_limit.is_some()) {
        return Err(CliError::new(
            "`--type` and `--limit` can only be used with `search`",
        ));
    }

    let command = match cmd_name.as_str() {
        "help" => return Ok(CliAction::Help),
        "version" => return Ok(CliAction::Version),
        "tui" => {
            expect_no_args("tui", rest)?;
            Command::Tui
        }
        "play" => {
            if rest.len() > 1 {
                return Err(CliError::new(
                    "`play` accepts at most one track, album, or playlist ID",
                ));
            }
            Command::Play {
                target: rest.first().cloned(),
            }
        }
        "pause" => {
            expect_no_args("pause", rest)?;
            Command::Pause
        }
        "toggle" => {
            expect_no_args("toggle", rest)?;
            Command::Toggle
        }
        "next" => {
            expect_no_args("next", rest)?;
            Command::Next
        }
        "prev" | "previous" => {
            expect_no_args(cmd_name, rest)?;
            Command::Prev
        }
        "stop" => {
            expect_no_args("stop", rest)?;
            Command::Stop
        }
        "seek" => {
            let target = expect_one_arg("seek", rest, "<+10s|-10s|mm:ss|seconds>")?;
            Command::Seek(parse_seek_target(target)?)
        }
        "vol" | "volume" => {
            if rest.len() > 1 {
                return Err(CliError::new(
                    "`vol` accepts at most one argument: `[0-100|+5|-5]`",
                ));
            }
            let target = match rest.first() {
                None => VolumeTarget::Get,
                Some(raw) => parse_volume_target(raw)?,
            };
            Command::Vol(target)
        }
        "status" => {
            expect_no_args("status", rest)?;
            Command::Status
        }
        "queue" => {
            expect_no_args("queue", rest)?;
            Command::Queue
        }
        "search" => {
            if rest.is_empty() {
                return Err(CliError::new("`search` requires a query"));
            }
            Command::Search {
                query: rest.join(" "),
                kind: search_type.unwrap_or(SearchType::All),
                limit: search_limit.unwrap_or(DEFAULT_SEARCH_LIMIT),
            }
        }
        "library" => {
            if rest.len() > 1 {
                return Err(CliError::new(
                    "`library` accepts at most one category: songs, albums, artists, playlists, or favorites",
                ));
            }
            let category = match rest.first() {
                None => LibraryCategory::Songs,
                Some(raw) => LibraryCategory::parse(raw)?,
            };
            Command::Library { category }
        }
        "album" => Command::Album {
            id: expect_one_arg("album", rest, "<album-id>")?.to_string(),
        },
        "playlist" => Command::Playlist {
            id: expect_one_arg("playlist", rest, "<playlist-id>")?.to_string(),
        },
        "artist" => Command::Artist {
            id: expect_one_arg("artist", rest, "<artist-id>")?.to_string(),
        },
        "lyrics" => Command::Lyrics {
            track_id: expect_one_arg("lyrics", rest, "<track-id>")?.to_string(),
        },
        other => {
            return Err(CliError::new(format!(
                "unknown command `{other}` (run `lyra-cli --help` for usage)"
            )));
        }
    };

    Ok(CliAction::Run { opts, command })
}

fn looks_like_negative_number_arg(arg: &str) -> bool {
    let Some(rest) = arg.strip_prefix('-') else {
        return false;
    };
    rest.as_bytes()
        .first()
        .is_some_and(|b| b.is_ascii_digit() || *b == b'.')
}

fn parse_limit(raw: &str) -> Result<usize, CliError> {
    let n: usize = raw
        .trim()
        .parse()
        .map_err(|_| CliError::new(format!("invalid `--limit` value `{raw}`")))?;
    if n == 0 {
        return Err(CliError::new("`--limit` must be at least 1"));
    }
    Ok(n)
}

fn expect_no_args(cmd: &str, rest: &[String]) -> Result<(), CliError> {
    if let Some(extra) = rest.first() {
        return Err(CliError::new(format!(
            "`{cmd}` does not take arguments (unexpected `{extra}`)"
        )));
    }
    Ok(())
}

fn expect_one_arg<'a>(cmd: &str, rest: &'a [String], usage: &str) -> Result<&'a str, CliError> {
    match rest {
        [only] if !only.trim().is_empty() => Ok(only.as_str()),
        [] => Err(CliError::new(format!("`{cmd}` requires {usage}"))),
        _ => Err(CliError::new(format!(
            "`{cmd}` expects exactly one argument ({usage})"
        ))),
    }
}

/// Parses a seek timestamp (`+10s`, `-10s`, `+1:30`, `1:30`, `1:02:03`, `90`, `90.5s`, `500ms`).
pub fn parse_seek_target(raw: &str) -> Result<SeekTarget, CliError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(CliError::new("seek target cannot be empty"));
    }

    let (sign, body) = if let Some(rest) = trimmed.strip_prefix('+') {
        (Some(1i64), rest)
    } else if let Some(rest) = trimmed.strip_prefix('-') {
        (Some(-1i64), rest)
    } else {
        (None, trimmed)
    };

    if body.is_empty() {
        return Err(CliError::new(format!("invalid seek target `{raw}`")));
    }

    let ms = parse_duration_ms(body)
        .ok_or_else(|| CliError::new(format!("invalid seek timestamp `{raw}`")))?;

    match sign {
        Some(dir) => {
            let signed = i64::try_from(ms)
                .map_err(|_| CliError::new(format!("seek offset `{raw}` is out of range")))?;
            Ok(SeekTarget::RelativeMs(signed.saturating_mul(dir)))
        }
        None => Ok(SeekTarget::AbsoluteMs(ms)),
    }
}

fn parse_duration_ms(body: &str) -> Option<u64> {
    if body.contains(':') {
        let parts: Vec<&str> = body.split(':').collect();
        if parts.len() != 2 && parts.len() != 3 {
            return None;
        }
        if parts.iter().any(|p| p.is_empty()) {
            return None;
        }
        let secs_f: f64 = parts.last()?.parse().ok()?;
        if !secs_f.is_finite() || secs_f < 0.0 || secs_f >= 60.0 {
            return None;
        }
        let (hours, mins): (u64, u64) = if parts.len() == 2 {
            (0, parts[0].parse().ok()?)
        } else {
            let h: u64 = parts[0].parse().ok()?;
            let m: u64 = parts[1].parse().ok()?;
            if m >= 60 {
                return None;
            }
            (h, m)
        };
        let whole_secs = hours
            .checked_mul(3600)?
            .checked_add(mins.checked_mul(60)?)?;
        let whole_ms = whole_secs.checked_mul(1_000)?;
        let sec_ms = (secs_f * 1_000.0).round() as u64;
        return whole_ms.checked_add(sec_ms);
    }

    if let Some(ms_str) = body.strip_suffix("ms") {
        let val: f64 = ms_str.parse().ok()?;
        if !val.is_finite() || val < 0.0 {
            return None;
        }
        return Some(val.round() as u64);
    }

    let secs_str = body.strip_suffix('s').unwrap_or(body);
    let secs: f64 = secs_str.parse().ok()?;
    if !secs.is_finite() || secs < 0.0 {
        return None;
    }
    Some((secs * 1_000.0).round() as u64)
}

/// Parses a volume argument (`0`..=`100`, `+5`, `-5`, optional trailing `%`).
pub fn parse_volume_target(raw: &str) -> Result<VolumeTarget, CliError> {
    let trimmed = raw.trim();
    let stripped = trimmed.strip_suffix('%').unwrap_or(trimmed);
    if stripped.is_empty() {
        return Err(CliError::new(format!("invalid volume `{raw}`")));
    }
    if let Some(rest) = stripped.strip_prefix('+') {
        let n: u8 = rest
            .parse()
            .map_err(|_| CliError::new(format!("invalid volume delta `{raw}`")))?;
        if n > 100 {
            return Err(CliError::new(format!(
                "volume delta `{raw}` must be between -100 and +100"
            )));
        }
        return Ok(VolumeTarget::Delta(i16::from(n)));
    }
    if let Some(rest) = stripped.strip_prefix('-') {
        let n: u8 = rest
            .parse()
            .map_err(|_| CliError::new(format!("invalid volume delta `{raw}`")))?;
        if n > 100 {
            return Err(CliError::new(format!(
                "volume delta `{raw}` must be between -100 and +100"
            )));
        }
        return Ok(VolumeTarget::Delta(-i16::from(n)));
    }
    let val: u8 = stripped.parse().map_err(|_| {
        CliError::new(format!(
            "invalid volume `{raw}`; expected 0-100 or +/-delta"
        ))
    })?;
    if val > 100 {
        return Err(CliError::new(format!(
            "volume `{raw}` out of range; expected 0-100"
        )));
    }
    Ok(VolumeTarget::Set(val))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<CliAction, CliError> {
        parse_args(args.iter().copied())
    }

    #[test]
    fn parses_playback_and_mode_flags() {
        assert_eq!(
            parse(&["play"]).unwrap(),
            CliAction::Run {
                opts: GlobalOptions::default(),
                command: Command::Play { target: None },
            }
        );
        assert_eq!(
            parse(&["--remote", "play", "1440935467"]).unwrap(),
            CliAction::Run {
                opts: GlobalOptions {
                    mode: ModeOverride::Remote,
                    mock: false,
                    json: false,
                },
                command: Command::Play {
                    target: Some("1440935467".into()),
                },
            }
        );
        assert_eq!(
            parse(&["--standalone", "play", "album-0"]).unwrap(),
            CliAction::Run {
                opts: GlobalOptions {
                    mode: ModeOverride::Standalone,
                    mock: false,
                    json: false,
                },
                command: Command::Play {
                    target: Some("album-0".into()),
                },
            }
        );
        assert_eq!(
            parse(&["--mock", "tui"]).unwrap(),
            CliAction::Run {
                opts: GlobalOptions {
                    mode: ModeOverride::Standalone,
                    mock: true,
                    json: false,
                },
                command: Command::Tui,
            }
        );
        assert_eq!(
            parse(&[]).unwrap(),
            CliAction::Run {
                opts: GlobalOptions::default(),
                command: Command::Default,
            }
        );
        assert_eq!(parse(&["-h"]).unwrap(), CliAction::Help);
        assert_eq!(parse(&["--help"]).unwrap(), CliAction::Help);
        assert_eq!(parse(&["-V"]).unwrap(), CliAction::Version);
        assert_eq!(parse(&["--version"]).unwrap(), CliAction::Version);
    }

    #[test]
    fn parses_seek_and_volume_including_negative_offsets() {
        assert_eq!(
            parse(&["seek", "+15s"]).unwrap(),
            CliAction::Run {
                opts: GlobalOptions::default(),
                command: Command::Seek(SeekTarget::RelativeMs(15_000)),
            }
        );
        assert_eq!(
            parse(&["seek", "-10s"]).unwrap(),
            CliAction::Run {
                opts: GlobalOptions::default(),
                command: Command::Seek(SeekTarget::RelativeMs(-10_000)),
            }
        );
        assert_eq!(
            parse(&["seek", "1:30"]).unwrap(),
            CliAction::Run {
                opts: GlobalOptions::default(),
                command: Command::Seek(SeekTarget::AbsoluteMs(90_000)),
            }
        );
        assert_eq!(
            parse(&["seek", "1:02:03"]).unwrap(),
            CliAction::Run {
                opts: GlobalOptions::default(),
                command: Command::Seek(SeekTarget::AbsoluteMs(3_723_000)),
            }
        );
        assert_eq!(
            parse(&["vol"]).unwrap(),
            CliAction::Run {
                opts: GlobalOptions::default(),
                command: Command::Vol(VolumeTarget::Get),
            }
        );
        assert_eq!(
            parse(&["vol", "+10"]).unwrap(),
            CliAction::Run {
                opts: GlobalOptions::default(),
                command: Command::Vol(VolumeTarget::Delta(10)),
            }
        );
        assert_eq!(
            parse(&["vol", "-5"]).unwrap(),
            CliAction::Run {
                opts: GlobalOptions::default(),
                command: Command::Vol(VolumeTarget::Delta(-5)),
            }
        );
        assert_eq!(
            parse(&["vol", "75%"]).unwrap(),
            CliAction::Run {
                opts: GlobalOptions::default(),
                command: Command::Vol(VolumeTarget::Set(75)),
            }
        );
    }

    #[test]
    fn parses_search_library_and_catalog_subcommands() {
        assert_eq!(
            parse(&[
                "search", "neon", "tides", "--type", "albums", "--limit", "5", "--json"
            ])
            .unwrap(),
            CliAction::Run {
                opts: GlobalOptions {
                    mode: ModeOverride::Auto,
                    mock: false,
                    json: true,
                },
                command: Command::Search {
                    query: "neon tides".into(),
                    kind: SearchType::Albums,
                    limit: 5,
                },
            }
        );
        assert_eq!(
            parse(&["search", "--type=songs", "--limit=3", "halo"]).unwrap(),
            CliAction::Run {
                opts: GlobalOptions::default(),
                command: Command::Search {
                    query: "halo".into(),
                    kind: SearchType::Songs,
                    limit: 3,
                },
            }
        );
        assert_eq!(
            parse(&["library"]).unwrap(),
            CliAction::Run {
                opts: GlobalOptions::default(),
                command: Command::Library {
                    category: LibraryCategory::Songs,
                },
            }
        );
        assert_eq!(
            parse(&["library", "favorites", "--json"]).unwrap(),
            CliAction::Run {
                opts: GlobalOptions {
                    json: true,
                    ..GlobalOptions::default()
                },
                command: Command::Library {
                    category: LibraryCategory::Favorites,
                },
            }
        );
        assert_eq!(
            parse(&["status", "--json"]).unwrap(),
            CliAction::Run {
                opts: GlobalOptions {
                    json: true,
                    ..GlobalOptions::default()
                },
                command: Command::Status,
            }
        );
        assert_eq!(
            parse(&["queue"]).unwrap(),
            CliAction::Run {
                opts: GlobalOptions::default(),
                command: Command::Queue,
            }
        );
        assert_eq!(
            parse(&["lyrics", "170000000000"]).unwrap(),
            CliAction::Run {
                opts: GlobalOptions::default(),
                command: Command::Lyrics {
                    track_id: "170000000000".into(),
                },
            }
        );
    }

    #[test]
    fn rejects_invalid_flags_conflicts_and_arguments() {
        assert!(parse(&["--remote", "--standalone", "status"]).is_err());
        assert!(parse(&["--remote", "--mock", "status"]).is_err());
        assert!(parse(&["--bogus"]).is_err());
        assert!(parse(&["unknowncmd"]).is_err());
        assert!(parse(&["search"]).is_err());
        assert!(parse(&["search", "foo", "--limit", "0"]).is_err());
        assert!(parse(&["search", "foo", "--type", "podcasts"]).is_err());
        assert!(parse(&["status", "--type", "songs"]).is_err());
        assert!(parse(&["pause", "extra"]).is_err());
        assert!(parse(&["album"]).is_err());
        assert!(parse(&["playlist"]).is_err());
        assert!(parse(&["artist"]).is_err());
        assert!(parse(&["lyrics"]).is_err());
        assert!(parse(&["seek"]).is_err());
        assert!(parse(&["seek", "1:60"]).is_err());
        assert!(parse(&["seek", "nope"]).is_err());
        assert!(parse(&["vol", "101"]).is_err());
        assert!(parse(&["vol", "+150"]).is_err());
        assert!(parse(&["library", "podcasts"]).is_err());
    }

    #[test]
    fn seek_timestamp_parser_covers_units_and_edge_cases() {
        assert_eq!(parse_seek_target("0").unwrap(), SeekTarget::AbsoluteMs(0));
        assert_eq!(
            parse_seek_target("90").unwrap(),
            SeekTarget::AbsoluteMs(90_000)
        );
        assert_eq!(
            parse_seek_target("90.5s").unwrap(),
            SeekTarget::AbsoluteMs(90_500)
        );
        assert_eq!(
            parse_seek_target("500ms").unwrap(),
            SeekTarget::AbsoluteMs(500)
        );
        assert_eq!(
            parse_seek_target("+1:30").unwrap(),
            SeekTarget::RelativeMs(90_000)
        );
        assert_eq!(
            parse_seek_target("-0:05.5").unwrap(),
            SeekTarget::RelativeMs(-5_500)
        );
        assert_eq!(
            parse_seek_target("-250ms").unwrap(),
            SeekTarget::RelativeMs(-250)
        );

        for bad in [
            "", "+", "-", "1:60", "1:60:00", "1:2:3:4", "abc", "NaN", "inf",
        ] {
            assert!(
                parse_seek_target(bad).is_err(),
                "expected `{bad}` to fail seek parsing"
            );
        }
    }

    #[test]
    fn help_text_marks_interactive_tui_and_standalone_playback_as_beta() {
        let help = help_text();
        assert!(help.contains("INTERACTIVE TERMINAL UI (Beta)"));
        assert!(help.contains("(Beta; default on a TTY)"));
        assert!(help.contains(
            "--standalone          Run headlessly without connecting to the Lyra GUI (Beta)"
        ));
        assert!(help.contains("standalone `play <id>` is Beta"));
    }
}
