//! Library songs with no catalog song behind them, such as files uploaded to iCloud Music
//! Library. Apple serves these as the plain, unencrypted file: there is no playlist, no
//! variant to choose and no FairPlay key. The file is downloaded whole before it plays, as
//! an MP4 may keep the index a decoder needs at its end.

use crate::{
    Error, Result,
    catalog::{Song, USER_AGENT, header_safe},
    hls::{AacVariant, CbcsMedia},
    stream::{Selected, Track},
};
use serde_json::{Value, json};
use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom, Write},
    os::unix::fs::FileExt,
    sync::Arc,
};

const PLAYBACK_URL: &str = "https://play.itunes.apple.com/WebObjects/MZPlay.woa/wa/webPlayback";
const MAX_BODY_BYTES: u64 = 4 << 20;
/// Long mixes are large, but nothing bigger than this is a song.
const MAX_FILE_BYTES: u64 = 2 << 30;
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
        variant: Selected::Aac(AacVariant {
            url: url.clone(),
            bitrate_kbps: 0,
        }),
        media: CbcsMedia {
            file_url: url,
            key_uris: Vec::new(),
            durations: Vec::new(),
            ranges: Vec::new(),
            init_range: None,
        },
        aac: None,
    }
}

/// A downloaded library file. Clones share one unnamed temporary file, which the system
/// removes with the last of them even if the process is killed.
#[derive(Debug, Clone)]
pub struct LibraryFile {
    file: Arc<File>,
    len: u64,
}

impl LibraryFile {
    /// Downloads `track`'s file. None once `cancelled`.
    pub fn download(
        agent: &ureq::Agent,
        track: &Track,
        cancelled: impl Fn() -> bool,
    ) -> Result<Option<LibraryFile>> {
        let dir = dirs::cache_dir()
            .ok_or_else(|| io::Error::other("no cache directory"))?
            .join("lyra");
        std::fs::create_dir_all(&dir)?;
        let mut file = tempfile::tempfile_in(dir)?;
        let mut received = 0;
        let mut attempt = 1;
        loop {
            match fetch(
                agent,
                &track.media.file_url,
                &mut file,
                &mut received,
                &cancelled,
            ) {
                Ok(true) => break,
                Ok(false) => return Ok(None),
                Err(e) if e.is_transient() && attempt < ATTEMPTS => {
                    log::warn!("library file download stopped ({e}), resuming at {received}");
                    attempt += 1;
                }
                Err(e) => return Err(e),
            }
        }
        Ok(Some(LibraryFile {
            file: Arc::new(file),
            len: received,
        }))
    }

    pub fn len(&self) -> u64 {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// A reader with its own position.
    pub fn reader(&self) -> LibraryReader {
        LibraryReader {
            file: self.clone(),
            at: 0,
        }
    }
}

/// Appends the rest of `url` to `file`. False when `cancelled` stopped it.
fn fetch(
    agent: &ureq::Agent,
    url: &str,
    file: &mut File,
    received: &mut u64,
    cancelled: &impl Fn() -> bool,
) -> Result<bool> {
    let mut request = agent.get(url).header("User-Agent", USER_AGENT);
    if *received > 0 {
        request = request.header("Range", &format!("bytes={received}-"));
    }
    let mut response = request.call()?;
    match response.status().as_u16() {
        206 if *received > 0 => {}
        200 => {
            // Also the answer of a server that ignores ranges: start over.
            file.set_len(0)?;
            file.rewind()?;
            *received = 0;
        }
        status => return Err(Error::Status(status)),
    }
    let expected = response.body().content_length().map(|n| *received + n);
    let mut body = response.body_mut().as_reader();
    let mut chunk = vec![0; 64 << 10];
    loop {
        if cancelled() {
            return Ok(false);
        }
        let n = body.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        file.write_all(&chunk[..n])?;
        *received += n as u64;
        if *received > MAX_FILE_BYTES {
            return Err(Error::Unavailable("the library file is too large".into()));
        }
    }
    if *received == 0 || expected.is_some_and(|len| *received < len) {
        return Err(io::Error::from(io::ErrorKind::UnexpectedEof).into());
    }
    Ok(true)
}

/// Reads a [`LibraryFile`].
#[derive(Debug)]
pub struct LibraryReader {
    file: LibraryFile,
    at: u64,
}

impl LibraryReader {
    pub fn file_len(&self) -> u64 {
        self.file.len
    }
}

impl Read for LibraryReader {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let n = self.file.file.read_at(out, self.at)?;
        self.at += n as u64;
        Ok(n)
    }
}

impl Seek for LibraryReader {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let at = match to {
            SeekFrom::Start(at) => Some(at),
            SeekFrom::End(by) => self.file.len.checked_add_signed(by),
            SeekFrom::Current(by) => self.at.checked_add_signed(by),
        };
        self.at = at.ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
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
        assert_eq!(found.media.file_url, "https://a.test/f?x=1");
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

    #[test]
    fn readers_keep_their_own_position() {
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(b"0123456789").unwrap();
        let file = LibraryFile {
            file: Arc::new(file),
            len: 10,
        };
        let (mut a, mut b) = (file.reader(), file.reader());
        let mut out = String::new();
        a.seek(SeekFrom::End(-3)).unwrap();
        a.read_to_string(&mut out).unwrap();
        assert_eq!(out, "789");
        out.clear();
        b.read_to_string(&mut out).unwrap();
        assert_eq!(out, "0123456789");
        assert!(b.seek(SeekFrom::Current(-11)).is_err());
    }
}
