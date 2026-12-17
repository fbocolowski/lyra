//! Playback of plain files in iCloud Music Library.

use crate::{
    Error, Result,
    catalog::{Song, USER_AGENT, header_safe},
    media::{Piece, Source},
    stream::{Selected, Track},
};
use serde_json::{Value, json};
use std::io::{self, Read, Seek, SeekFrom};

const PLAYBACK_URL: &str = "https://play.itunes.apple.com/WebObjects/MZPlay.woa/wa/webPlayback";
const MAX_BODY_BYTES: u64 = 4 << 20;
/// Long mixes are large, but nothing bigger than this is a song.
const MAX_FILE_BYTES: u64 = 2 << 30;
// Bound any response we have in flight when the demuxer seeks to another byte range.
const RANGE_BYTES: u64 = 256 << 10;
const ATTEMPTS: u32 = 3;

/// Whether `id` is a library song id (`i.…`) instead of a numeric catalog id.
pub fn is_library_id(id: &str) -> bool {
    id.len() <= 64
        && id
            .strip_prefix("i.")
            .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric()))
}

/// Asks Apple for the file behind library song `id`. The track has no duration: the caller
/// knows it from the library.
pub fn resolve(
    agent: &ureq::Agent,
    developer_token: &str,
    media_user_token: &str,
    id: &str,
) -> Result<Track> {
    if !is_library_id(id) {
        return Err(Error::Catalog("invalid library song id".into()));
    }
    if developer_token.is_empty() || !header_safe(developer_token) {
        return Err(Error::Catalog("invalid developer token".into()));
    }
    if media_user_token.is_empty() || !header_safe(media_user_token) {
        return Err(Error::Catalog("invalid media-user-token".into()));
    }
    // Request shape from vibez's FetchLibraryAssetURL (MIT).
    let request = json!({ "universalLibraryId": id, "isLibrary": true }).to_string();
    let body = crate::retry("library song request", || {
        let mut response = agent
            .post(PLAYBACK_URL)
            .header("Authorization", &format!("Bearer {developer_token}"))
            .header("X-Apple-Music-User-Token", media_user_token)
            .header("Origin", "https://music.apple.com")
            .header("Referer", "https://music.apple.com/")
            .header("User-Agent", USER_AGENT)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json")
            .send(request.as_str())?;
        match response.status().as_u16() {
            200 => Ok(response
                .body_mut()
                .with_config()
                .limit(MAX_BODY_BYTES)
                .read_to_vec()?),
            status => Err(Error::Status(status)),
        }
    })?;
    Ok(track(id, parse_asset(id, &body)?))
}

/// The file's URL in a `webPlayback` answer.
fn parse_asset(id: &str, body: &[u8]) -> Result<String> {
    let json: Value =
        serde_json::from_slice(body).map_err(|_| Error::Catalog("invalid JSON response".into()))?;
    let url = json
        .pointer("/songList/0/assets/0/URL")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            let why = ["customerMessage", "failureType"]
                .iter()
                .find_map(|key| json.get(key)?.as_str())
                .unwrap_or("Apple returned no file");
            Error::Unavailable(format!("library song {id} ({why})"))
        })?;
    match url::Url::parse(url) {
        Ok(parsed) if parsed.scheme() == "https" => Ok(url.to_owned()),
        _ => Err(Error::Unavailable(format!("library song {id}"))),
    }
}

/// A [`Track`] for a plain file. What it is encoded as is only known once it is opened.
fn track(id: &str, url: String) -> Track {
    Track {
        song: Song {
            id: id.to_owned(),
            name: String::new(),
            artist: String::new(),
            album: String::new(),
            duration_ms: 0,
            enhanced_hls: None,
            audio_traits: Vec::new(),
        },
        variant: Selected::File { url },
        media: None,
        aac: None,
    }
}

/// A seekable view of a plain CDN file backed by the shared sparse media cache.
/// Keep a full response open across seeks when the CDN ignores Range. Reads
/// behind its cursor come from the cache, forward seeks fill the missing bytes.
pub struct LibraryReader {
    source: Source,
    agent: ureq::Agent,
    piece: Option<Piece>,
    whole: Option<Piece>,
    sequential: bool,
    cancelled: Box<dyn Fn() -> bool + Send + Sync>,
    len: u64,
    at: u64,
}

impl LibraryReader {
    pub fn open(
        agent: ureq::Agent,
        track: &Track,
        cancelled: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Result<Self> {
        let Selected::File { url } = &track.variant else {
            return Err(Error::Unavailable("expected a library file".into()));
        };
        let source = Source::new(url.clone(), 1, true)?;
        Self::from_source(agent, source, Box::new(cancelled))
    }

    fn from_source(
        agent: ureq::Agent,
        source: Source,
        cancelled: Box<dyn Fn() -> bool + Send + Sync>,
    ) -> Result<Self> {
        let mut failures = 0;
        let piece = loop {
            check_cancelled(&*cancelled)?;
            match source.open_file_range(&agent, 0, RANGE_BYTES, false) {
                Ok(piece) => break piece,
                Err(e) if retryable_range(&e) && failures + 1 < ATTEMPTS => {
                    std::thread::sleep(crate::RETRY_DELAYS[failures as usize]);
                    failures += 1;
                }
                Err(e) => return Err(e),
            }
        };
        let len = piece
            .total
            .filter(|len| (1..=MAX_FILE_BYTES).contains(len))
            .ok_or_else(|| Error::Unavailable("library file has no usable byte length".into()))?;
        let mut reader = Self {
            source,
            agent,
            piece: None,
            whole: None,
            sequential: false,
            cancelled,
            len,
            at: 0,
        };
        reader.install(piece);
        Ok(reader)
    }

    pub fn file_len(&self) -> u64 {
        self.len
    }

    fn install(&mut self, piece: Piece) {
        if piece.whole_file {
            self.sequential = true;
            self.whole = Some(piece);
        } else {
            self.piece = Some(piece);
        }
    }

    fn read_piece(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.piece.is_none() && self.whole.as_ref().is_none_or(|p| p.position() > self.at) {
            self.next_piece()?;
        }
        if let Some(piece) = &mut self.piece {
            return piece.read(out);
        }
        let whole = self.whole.as_mut().expect("installed a full response");
        if whole.position() < self.at {
            let mut buf = [0; 32 << 10];
            while whole.position() < self.at {
                check_cancelled(&*self.cancelled)?;
                let n = (self.at - whole.position()).min(buf.len() as u64) as usize;
                whole.read(&mut buf[..n])?;
            }
        }
        whole.read(out)
    }

    fn next_piece(&mut self) -> io::Result<()> {
        let stop = (self.at + RANGE_BYTES).min(self.len);
        let piece = self
            .source
            .open_file_range(&self.agent, self.at, stop, self.sequential)
            .map_err(io::Error::other)?;
        if piece.total != Some(self.len) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "library file length changed",
            ));
        }
        self.install(piece);
        Ok(())
    }
}

fn check_cancelled(cancelled: &dyn Fn() -> bool) -> io::Result<()> {
    if cancelled() {
        return Err(io::Error::other("library file read cancelled"));
    }
    Ok(())
}

impl Read for LibraryReader {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() || self.at >= self.len {
            return Ok(0);
        }
        let mut failures = 0;
        loop {
            check_cancelled(&*self.cancelled)?;
            match self.read_piece(out) {
                Ok(0) => self.piece = None,
                Ok(n) => {
                    self.at += n as u64;
                    return Ok(n);
                }
                Err(e) => {
                    self.piece = None;
                    self.whole = None;
                    failures += 1;
                    let retry = e
                        .get_ref()
                        .and_then(|e| e.downcast_ref::<Error>())
                        .map_or(e.kind() != io::ErrorKind::InvalidData, retryable_range);
                    if !retry || failures == ATTEMPTS {
                        // A truncated response is a network error, not the EOF that
                        // the file demuxer should interpret as natural completion.
                        return Err(if e.kind() == io::ErrorKind::UnexpectedEof {
                            io::Error::other(e)
                        } else {
                            e
                        });
                    }
                }
            }
        }
    }
}

fn retryable_range(error: &Error) -> bool {
    matches!(error, Error::Http(_) | Error::Status(429 | 500..=599))
}

impl Seek for LibraryReader {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let at = match to {
            SeekFrom::Start(at) => Some(at),
            SeekFrom::End(by) => self.len.checked_add_signed(by),
            SeekFrom::Current(by) => self.at.checked_add_signed(by),
        }
        .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
        if self.at != at {
            self.piece = None;
            if let Some(whole) = &mut self.whole
                && at < whole.position()
            {
                whole.flush_cache();
            }
            self.at = at;
        }
        Ok(self.at)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tells_library_ids_from_catalog_ids() {
        assert!(is_library_id("i.AbCd1234EfGh"));
        for id in ["1450030121", "i.", "", "i.a/b", "i.a?b", "p.abc", "pl.abc"] {
            assert!(!is_library_id(id), "{id}");
        }
    }

    #[test]
    fn finds_the_file_in_the_answer() {
        let body = br#"{"songList":[{"songId":"-1","assets":[{"URL":"https://a.test/f?x=1"}]}]}"#;
        let found = track("i.a", parse_asset("i.a", body).unwrap());
        assert_eq!(found.variant.url(), "https://a.test/f?x=1");
        assert!(found.is_library_file());
        assert!(!found.is_downloaded());
    }

    #[test]
    fn answers_without_a_usable_file_are_unavailable() {
        for body in [
            r#"{}"#,
            r#"{"songList":[]}"#,
            r#"{"songList":[{"assets":[]}]}"#,
            r#"{"failureType":"3077","customerMessage":"no"}"#,
            r#"{"songList":[{"assets":[{"URL":"http://a.test/f"}]}]}"#,
            r#"{"songList":[{"assets":[{"URL":"file:///etc/passwd"}]}]}"#,
        ] {
            assert!(
                matches!(
                    parse_asset("i.a", body.as_bytes()),
                    Err(Error::Unavailable(_))
                ),
                "{body}"
            );
        }
    }

    fn server(replies: Vec<(String, String)>) -> (String, std::thread::JoinHandle<()>) {
        use std::{
            io::{BufRead, BufReader, Write},
            net::TcpListener,
            thread,
            time::{Duration, Instant},
        };

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}/plain", listener.local_addr().unwrap());
        let worker = thread::spawn(move || {
            for (range, reply) in replies {
                let start = Instant::now();
                let mut socket = loop {
                    match listener.accept() {
                        Ok((socket, _)) => break socket,
                        Err(e)
                            if e.kind() == io::ErrorKind::WouldBlock
                                && start.elapsed() < Duration::from_secs(3) =>
                        {
                            thread::sleep(Duration::from_millis(1));
                        }
                        Err(e) => panic!("{e}"),
                    }
                };
                socket
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                let headers: Vec<_> = BufReader::new(&socket)
                    .lines()
                    .map(|line| line.unwrap().to_ascii_lowercase())
                    .take_while(|line| !line.is_empty())
                    .collect();
                assert!(
                    headers.contains(&format!("range: bytes={range}")),
                    "{headers:?}"
                );
                socket.write_all(reply.as_bytes()).unwrap();
            }
        });
        (url, worker)
    }

    fn full_response(body: &str) -> String {
        format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    }

    #[test]
    fn full_body_streams_through_forward_and_backward_seeks() {
        let body = format!(
            "head{}mdat{}moov",
            "a".repeat(RANGE_BYTES as usize),
            "b".repeat(123)
        );
        let (url, worker) = server(vec![(
            format!("0-{}", RANGE_BYTES - 1),
            full_response(&body),
        )]);
        let dir = tempfile::tempdir().unwrap();
        let asset = crate::cache::Asset::in_dir(dir.path().into(), &url, 1);
        let source = Source::new(url, 1, false)
            .unwrap()
            .with_asset(asset.clone());
        let mut reader = LibraryReader::from_source(
            ureq::Agent::new_with_defaults(),
            source,
            Box::new(|| false),
        )
        .unwrap();
        assert_eq!(reader.file_len(), body.len() as u64);
        let mut bytes = [0; 4];
        reader.read_exact(&mut bytes).unwrap();
        assert_eq!(&bytes, b"head");
        reader.seek(SeekFrom::Start(RANGE_BYTES + 4)).unwrap();
        reader.read_exact(&mut bytes).unwrap();
        assert_eq!(&bytes, b"mdat");
        reader.rewind().unwrap();
        reader.read_exact(&mut bytes).unwrap();
        assert_eq!(&bytes, b"head");
        reader.seek(SeekFrom::End(-4)).unwrap();
        reader.read_exact(&mut bytes).unwrap();
        assert_eq!(&bytes, b"moov");
        reader.seek(SeekFrom::Start(RANGE_BYTES)).unwrap();
        reader.read_exact(&mut bytes).unwrap();
        assert_eq!(&bytes, b"aaaa");
        worker.join().unwrap();
        assert_eq!(asset.trim(u64::MAX).unwrap(), body.len() as u64);
    }

    #[test]
    fn a_nonzero_range_can_also_return_the_entire_file() {
        let (url, worker) = server(vec![
            (format!("0-{}", RANGE_BYTES - 1), "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-3/12\r\nContent-Length: 4\r\nConnection: close\r\n\r\nhead".into()),
            ("8-11".into(), full_response("headbodytail")),
        ]);
        let source = Source::new(url, 1, false).unwrap();
        let mut reader = LibraryReader::from_source(
            ureq::Agent::new_with_defaults(),
            source,
            Box::new(|| false),
        )
        .unwrap();
        reader.seek(SeekFrom::Start(8)).unwrap();
        let mut bytes = Vec::new();
        reader.read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, b"tail");
        worker.join().unwrap();
    }

    #[test]
    fn sparse_file_ranges_are_counted_reused_and_evicted() {
        let stop = RANGE_BYTES - 1;
        let total = RANGE_BYTES * 4;
        let at = total - 4;
        let response = |range, data: &str| {
            format!(
                "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {range}/{total}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{data}",
                data.len()
            )
        };
        let (url, worker) = server(vec![
            (format!("0-{stop}"), response("0-3", "head")),
            (
                format!("{at}-{}", total - 1),
                response(format!("{at}-{}", total - 1).as_str(), "tail"),
            ),
        ]);
        let dir = tempfile::tempdir().unwrap();
        let asset = crate::cache::Asset::in_dir(dir.path().into(), &url, 1);
        let open = || {
            let source = Source::new(url.clone(), 1, false)
                .unwrap()
                .with_asset(asset.clone());
            LibraryReader::from_source(ureq::Agent::new_with_defaults(), source, Box::new(|| false))
                .unwrap()
        };
        let mut reader = open();
        let mut bytes = [0; 4];
        reader.read_exact(&mut bytes).unwrap();
        assert_eq!(&bytes, b"head");
        assert_eq!(reader.seek(SeekFrom::End(-4)).unwrap(), at);
        reader.read_exact(&mut bytes).unwrap();
        assert_eq!(&bytes, b"tail");
        drop(reader);
        worker.join().unwrap();

        assert_eq!(asset.trim(u64::MAX).unwrap(), 8);
        let mut reopened = open();
        reopened.read_exact(&mut bytes).unwrap();
        assert_eq!(&bytes, b"head");
        reopened.seek(SeekFrom::End(-4)).unwrap();
        reopened.read_exact(&mut bytes).unwrap();
        assert_eq!(&bytes, b"tail");
        drop(reopened);
        assert_eq!(asset.trim(7).unwrap(), 0);
        assert!(asset.lookup(0).bytes.is_none());
        assert!(asset.lookup(at).bytes.is_none());
    }

    #[test]
    fn interrupted_body_resumes_at_the_bytes_already_read() {
        let (url, worker) = server(vec![
            (
                format!("0-{}", RANGE_BYTES - 1),
                "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-3/4\r\nContent-Length: 4\r\nConnection: close\r\n\r\nhe".into(),
            ),
            (
                "2-3".into(),
                "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 2-3/4\r\nContent-Length: 2\r\nConnection: close\r\n\r\nad".into(),
            ),
        ]);
        let source = Source::new(url, 1, false).unwrap();
        let mut reader = LibraryReader::from_source(
            ureq::Agent::new_with_defaults(),
            source,
            Box::new(|| false),
        )
        .unwrap();
        let mut bytes = Vec::new();
        reader.read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, b"head");
        worker.join().unwrap();
    }

    #[test]
    fn rejects_an_inconsistent_content_range() {
        let (url, worker) = server(vec![(
            format!("0-{}", RANGE_BYTES - 1),
            "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 1-4/10\r\nContent-Length: 4\r\nConnection: close\r\n\r\nbody".into()
        )]);
        let source = Source::new(url, 1, false).unwrap();
        let result = LibraryReader::from_source(
            ureq::Agent::new_with_defaults(),
            source,
            Box::new(|| false),
        );
        assert!(matches!(result, Err(Error::Io(e)) if e.kind() == io::ErrorKind::InvalidData));
        worker.join().unwrap();
    }
}
