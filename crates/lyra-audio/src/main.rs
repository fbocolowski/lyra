use lyra_audio::{ChannelLayout, Decoder, Output, Player, QueuedTrack, TransitionMode};
use lyra_stream::stream::Want;
use std::path::PathBuf;
use std::time::Instant;

const HELP: &str = "\
lyra-audio --list-outputs
lyra-audio [--check [--dump PCM] | --exclusive | --strict-rate] [--target NODE] [--crossfade SECS | --automix] FILE...
lyra-audio [--check | --exclusive | --strict-rate] [--target NODE] [--standard | --aac | --atmos [--binaural]] [--start SECS] --apple SONG_ID
lyra-audio [--crossfade SECS | --automix] [--target NODE] [--start SECS] --apple SONG_ID --then SONG_ID

--list-outputs list PipeWire outputs (NODE names for --target)
--check        decode without opening a sound device
--dump PCM     with --check, also write the PCM as raw S32LE
--crossfade    join the files with a crossfade instead of playing each on its own
--automix      join the files with AutoMix
--strict-rate  disable PipeWire resampling and fail if the graph clock differs
--apple        stream an Apple Music song (needs Lyra's saved sign-in; quit Lyra first)
--standard     cap Apple Music at 48 kHz instead of 192 kHz
--aac          stream Apple Music's 256 kbps AAC instead of ALAC
--atmos        stream Apple Music's Dolby Atmos (E-AC-3 JOC) rendition
--binaural     with --atmos, force 7.1.4 binaural HRTF rendering for headphones";

fn main() {
    let code = run().map_or_else(
        |e| {
            eprintln!("lyra-audio: {e}");
            1
        },
        |()| 0,
    );
    lyra_fairplay::exit(code)
}

/// One line per sink: `*` marks the system default, `-` one with nothing plugged in.
fn list_outputs() -> Result<(), Box<dyn std::error::Error>> {
    for d in lyra_audio::output_devices()? {
        let mark = match (d.is_default, d.available) {
            (_, false) => '-',
            (true, true) => '*',
            (false, true) => ' ',
        };
        println!(
            "{mark} {:<24} {:<11} {}",
            d.description,
            format!("{:?}", d.kind),
            d.node_name
        );
    }
    Ok(())
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn")).init();
    let mut output = Output::default();
    let mut check = false;
    let mut apple: Option<String> = None;
    let mut then = None;
    let mut hi_res = true;
    let mut aac = false;
    let mut atmos = false;
    let mut binaural = false;
    let mut start = 0.0;
    let mut dump = None;
    let mut join = None;
    let mut args = std::env::args_os().skip(1);
    let mut paths = Vec::new();
    let value = |args: &mut std::iter::Skip<std::env::ArgsOs>, what: &str| {
        args.next()
            .and_then(|v| v.into_string().ok())
            .ok_or_else(|| format!("missing or invalid {what}"))
    };
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--check") => check = true,
            Some("--exclusive") => output.exclusive = true,
            Some("--strict-rate") => output.strict_rate = true,
            Some("--standard") => hi_res = false,
            Some("--aac") => aac = true,
            Some("--atmos") => atmos = true,
            Some("--binaural") => binaural = true,
            Some("--target") => output.target = Some(value(&mut args, "PipeWire target")?),
            Some("--apple") => apple = Some(value(&mut args, "song id")?),
            Some("--then") => then = Some(value(&mut args, "song id")?),
            Some("--dump") => dump = Some(PathBuf::from(value(&mut args, "dump path")?)),
            Some("--start") => start = value(&mut args, "start time")?.parse()?,
            Some("--crossfade") => {
                let secs = value(&mut args, "crossfade length")?.parse()?;
                join = Some(TransitionMode::crossfade(secs, false));
            }
            Some("--automix") => join = Some(TransitionMode::AutoMix),
            Some("--list-outputs") => return list_outputs(),
            Some("--help" | "-h") => {
                println!("{HELP}");
                return Ok(());
            }
            _ if arg.to_string_lossy().starts_with('-') => {
                return Err("unknown option, see --help".into());
            }
            _ => paths.push(PathBuf::from(arg)),
        }
    }
    if (paths.is_empty() == apple.is_none())
        || (check && (output.exclusive || output.strict_rate || output.target.is_some()))
        || (dump.is_some() && !check)
        || (aac && (apple.is_none() || !hi_res || atmos))
        || (atmos && (apple.is_none() || !hi_res))
        || (binaural && !atmos)
        || (join.is_some() && (check || (paths.is_empty() && then.is_none())))
        || (then.is_some() && (join.is_none() || apple.is_none()))
    {
        return Err("expected audio files or --apple, and compatible options, see --help".into());
    }
    if let Some(id) = apple {
        let want = if atmos {
            Want::Atmos
        } else if aac {
            Want::Aac
        } else {
            Want::Alac { hi_res }
        };
        let spatial = if binaural {
            lyra_core::SpatialMode::On
        } else {
            lyra_core::SpatialMode::Auto
        };
        let layout = if atmos && !check {
            match lyra_audio::output_devices() {
                Ok(devices) => {
                    let sink = output
                        .target
                        .as_deref()
                        .and_then(|t| devices.iter().find(|d| d.node_name == t && d.available))
                        .or_else(|| devices.iter().find(|d| d.is_default && d.available));
                    if let Some(sink) = sink {
                        output.surround_rear_51 = sink.surround_rear_51;
                        ChannelLayout::from_sink(sink.channels, sink.kind, spatial)
                    } else if binaural {
                        ChannelLayout::Binaural
                    } else {
                        ChannelLayout::Stereo
                    }
                }
                Err(_) if binaural => ChannelLayout::Binaural,
                Err(_) => ChannelLayout::Stereo,
            }
        } else if atmos && binaural {
            ChannelLayout::Binaural
        } else {
            ChannelLayout::Stereo
        };
        let session = Session::open()?;
        if let (Some(then), Some(mode)) = (then, join) {
            let analyses = session.analysis(&id).zip(session.analysis(&then));
            let playing =
                open_apple(&session, &id, want, layout, start)?.ok_or("nothing to play")?;
            let next = open_apple(&session, &then, want, layout, 0.0)?.ok_or("nothing to play")?;
            output.start_offset = std::time::Duration::from_secs_f64(start);
            let player = Player::open_decoder(playing, output)?;
            player.queue_next(QueuedTrack {
                track_id: then,
                decoder: next,
                mode,
                same_album: false,
                duration: None,
                loudness_gain_db: None,
                analyses,
            });
            println!("{} frames submitted", player.wait()?);
            return Ok(());
        }
        if let Some(decoder) = open_apple(&session, &id, want, layout, start)? {
            play(decoder, check, dump, &output)?;
        }
        return Ok(());
    }
    if let Some(mode) = join {
        return play_joined(&paths, mode, output);
    }
    for path in paths {
        play(Decoder::open(path)?, check, dump.clone(), &output)?;
    }
    Ok(())
}

/// Plays `paths` as one queue.
fn play_joined(
    paths: &[PathBuf],
    mode: TransitionMode,
    output: Output,
) -> Result<(), Box<dyn std::error::Error>> {
    let player = Player::open_decoder(Decoder::open(&paths[0])?, output)?;
    for (played, path) in paths[1..].iter().enumerate() {
        player.queue_next(QueuedTrack {
            track_id: path.to_string_lossy().into_owned(),
            decoder: Decoder::open(path)?,
            mode,
            same_album: false,
            duration: None,
            loudness_gain_db: None,
            analyses: None,
        });
        while player.track_transitions() <= played as u64
            && matches!(
                player.state(),
                lyra_audio::PlayerState::Playing | lyra_audio::PlayerState::Starting
            )
        {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        println!("{} plays", path.display());
    }
    println!("{} frames submitted", player.wait()?);
    Ok(())
}

fn play(
    mut decoder: Decoder,
    check: bool,
    dump: Option<PathBuf>,
    output: &Output,
) -> Result<(), Box<dyn std::error::Error>> {
    let format = decoder.format();
    if check {
        let started = Instant::now();
        let mut frames = 0usize;
        // FNV-1a over the PCM, to compare two decodes bit for bit.
        let mut hash = 0xcbf2_9ce4_8422_2325u64;
        let mut dump = dump
            .map(|p| std::fs::File::create(p).map(std::io::BufWriter::new))
            .transpose()?;
        let mut bytes = Vec::new();
        while let Some(block) = decoder.next_block()? {
            if frames == 0 {
                eprintln!("first PCM after {} ms", started.elapsed().as_millis());
            }
            frames += block.len() / usize::from(format.channels);
            bytes.clear();
            bytes.extend(block.iter().flat_map(|s| s.to_le_bytes()));
            for &byte in &bytes {
                hash = (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3);
            }
            if let Some(out) = &mut dump {
                std::io::Write::write_all(out, &bytes)?;
            }
        }
        if let Some(mut out) = dump {
            std::io::Write::flush(&mut out)?;
        }
        if frames == 0 {
            return Err("empty audio track".into());
        }
        eprintln!("decoded in {:.2} s", started.elapsed().as_secs_f64());
        println!(
            "{} {} Hz {} ch, {frames} frames decoded, PCM FNV-1a {hash:016x}",
            format.codec, format.rate, format.channels
        );
        return Ok(());
    }
    let player = Player::open_decoder(decoder, output.clone())?;
    println!(
        "{} {} Hz → PipeWire S32LE {} ch",
        format.codec, format.rate, format.channels
    );
    println!("{} frames submitted", player.wait()?);
    Ok(())
}

struct Session {
    fairplay: std::sync::Arc<lyra_fairplay::FairPlay>,
    developer_token: String,
    media_user_token: String,
    storefront: String,
}

impl Session {
    /// FairPlay starts first: its native init sets environment variables, which
    /// must not race PipeWire's threads.
    fn open() -> Result<Self, Box<dyn std::error::Error>> {
        let paths =
            lyra_fairplay::Paths::discover().ok_or("Lyra's FairPlay files are not installed")?;
        let t = Instant::now();
        let fairplay = lyra_fairplay::FairPlay::start(&paths)?;
        eprintln!("FairPlay ready in {} ms", t.elapsed().as_millis());
        let media_user_token = fairplay
            .media_user_token()
            .ok_or("not signed in: sign in to Lyra first")?;
        let developer_token = lyra_apple::AppleMusic::fetch_developer_token()?;
        let storefront = lyra_apple::AppleMusic::new(lyra_core::Credentials {
            developer_token: developer_token.clone(),
            media_user_token: media_user_token.clone(),
            storefront: String::new(),
        })
        .account_storefront()?;
        Ok(Self {
            fairplay,
            developer_token,
            media_user_token,
            storefront,
        })
    }

    fn analysis(&self, id: &str) -> Option<std::sync::Arc<lyra_core::SongAnalysis>> {
        lyra_stream::catalog::analysis(
            &lyra_stream::agent(),
            &self.developer_token,
            &self.media_user_token,
            &self.storefront,
            id,
        )
        .ok()?
        .map(std::sync::Arc::new)
    }
}

fn open_apple(
    session: &Session,
    id: &str,
    want: Want,
    layout: ChannelLayout,
    start: f64,
) -> Result<Option<Decoder>, Box<dyn std::error::Error>> {
    let Session {
        fairplay,
        developer_token,
        media_user_token,
        storefront,
    } = session;
    let agent = lyra_stream::agent();
    let t = Instant::now();
    let track = lyra_stream::stream::Track::resolve_with_device_hls(
        &agent,
        developer_token,
        media_user_token,
        storefront,
        id,
        want,
        |song_id| fairplay.hls_url(song_id),
    )?;
    eprintln!("track resolved in {} ms", t.elapsed().as_millis());
    let Some(f) = track.format() else {
        let (developer_token, media_user_token) =
            (developer_token.clone(), media_user_token.clone());
        let reader = lyra_stream::library::LibraryReader::open_with_refresh(
            agent,
            &track,
            || false,
            move |agent, id| {
                lyra_stream::library::lookup_url(agent, &developer_token, &media_user_token, id)
            },
        )?;
        return Ok(Some(Decoder::library(
            reader,
            std::time::Duration::try_from_secs_f64(start)?,
        )?));
    };
    let label = match (f.sample_rate, f.bits, f.bitrate_kbps) {
        (Some(rate), Some(bits), _) => format!("{rate} Hz / {bits} bit"),
        (_, _, Some(kbps)) => format!("{kbps} kbps"),
        _ => "unlabelled".into(),
    };
    println!(
        "{} — {}: {} {label} (master label), {:.1} s",
        track.song.name,
        track.song.artist,
        f.codec.as_str().to_ascii_uppercase(),
        track.duration_ms() as f64 / 1000.0
    );
    if track.is_at_end(start) {
        println!("0 frames (start position is at or past the end)");
        return Ok(None);
    }
    let t = Instant::now();
    let stream =
        lyra_stream::stream::AudioStream::open(&agent, &track, fairplay.decryptor(), start)?;
    eprintln!("stream opened in {} ms", t.elapsed().as_millis());
    let init = stream.init();
    println!(
        "stream: {} Hz / {} bit, {} channels, {} priming frames dropped",
        init.sample_rate,
        init.bits,
        init.channels,
        stream.discard_frames()
    );
    Ok(Some(Decoder::apple_with_layout(stream, layout)?))
}
