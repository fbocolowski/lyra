//! Play-counting, queue, and Last.fm protocol tests. HTTP tests talk to a fake server on a
//! random local port; time is injected so pause/seek/repeat do not sleep.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use lyra_core::{PlayerState, PlayerStatus, Track};

use crate::clock::ManualClock;
use crate::queue::{self, QueuedScrobble};
use crate::{BuildOptions, ScrobbleConfig, ScrobbleError, Scrobbler, lock};

const UNIX_BASE: u64 = 1_700_000_000;
const SECRET: &str = "super-secret-value";
const SESSION: &str = "session-key-value";

fn config() -> ScrobbleConfig {
    ScrobbleConfig {
        api_key: "testkey".into(),
        api_secret: SECRET.into(),
    }
}

fn temp_queue(name: &str) -> PathBuf {
    static N: AtomicU64 = AtomicU64::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("lyra-scrobble-{name}-{n}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("scrobble-queue.json")
}

fn scrobbler(session: Option<&str>, base: &str, path: &Path, clock: Arc<ManualClock>) -> Scrobbler {
    Scrobbler::with_options(
        config(),
        session.map(str::to_string),
        BuildOptions {
            api_base: base.to_string(),
            queue_path: path.to_path_buf(),
            clock,
        },
    )
}

fn track(id: &str, duration_ms: u64) -> Track {
    Track {
        id: id.into(),
        title: format!("Title {id}"),
        artist: "Artist".into(),
        album: "Album".into(),
        duration_ms,
        track_number: Some(3),
        ..Track::default()
    }
}

fn at(state: PlayerState, position_ms: u64, duration_ms: u64) -> PlayerStatus {
    PlayerStatus {
        state,
        position: Duration::from_millis(position_ms),
        duration: Duration::from_millis(duration_ms),
        ..PlayerStatus::default()
    }
}

fn queue_of(scrobbler: &Scrobbler) -> Vec<QueuedScrobble> {
    lock(&scrobbler.inner.runtime).queue.scrobbles.clone()
}

fn session_of(scrobbler: &Scrobbler) -> Option<String> {
    lock(&scrobbler.inner.session).key.clone()
}

struct Harness {
    scrobbler: Scrobbler,
    clock: Arc<ManualClock>,
    path: PathBuf,
}

impl Harness {
    fn new(session: Option<&str>) -> Self {
        let path = temp_queue("play");
        let clock = ManualClock::new(UNIX_BASE);
        let scrobbler = scrobbler(
            session,
            "http://127.0.0.1:9/2.0/",
            &path,
            Arc::clone(&clock),
        );
        Self {
            scrobbler,
            clock,
            path,
        }
    }

    fn tick(&self, track: Option<&Track>, status: &PlayerStatus) {
        self.scrobbler.tick(track, status);
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
        if let Some(dir) = self.path.parent() {
            let _ = std::fs::remove_dir(dir);
        }
    }
}

#[test]
fn public_types_are_thread_safe() {
    fn check_handle<T: Clone + Send + Sync>() {}
    fn check_error<T: std::error::Error + Send + Sync>() {}
    check_handle::<Scrobbler>();
    check_error::<ScrobbleError>();
}

#[test]
fn debug_redacts_secret_and_session_key() {
    let shown = format!("{:?}", config());
    assert!(!shown.contains(SECRET));
    assert!(shown.contains("<redacted>"));

    let path = temp_queue("debug");
    let clock = ManualClock::new(UNIX_BASE);
    let scrobbler = scrobbler(Some(SESSION), "http://127.0.0.1:9/2.0/", &path, clock);
    let shown = format!("{scrobbler:?}");
    assert!(!shown.contains(SECRET));
    assert!(!shown.contains(SESSION));
    assert!(shown.contains("signed_in"));
}

#[test]
fn queue_path_is_lyra_state_file() {
    let path = crate::default_queue_path();
    assert_eq!(
        path.file_name().and_then(|s| s.to_str()),
        Some("scrobble-queue.json")
    );
    assert_eq!(
        path.parent()
            .and_then(|p| p.file_name())
            .and_then(|s| s.to_str()),
        Some("lyra")
    );
}

#[test]
fn half_duration_queues_with_the_start_timestamp() {
    let h = Harness::new(Some(SESSION));
    let track = track("song", 180_000);
    h.tick(Some(&track), &at(PlayerState::Playing, 0, 180_000));
    h.clock.advance(Duration::from_millis(89_999));
    h.tick(Some(&track), &at(PlayerState::Playing, 89_999, 180_000));
    assert!(
        queue_of(&h.scrobbler).is_empty(),
        "just under half does not count"
    );

    h.clock.advance(Duration::from_millis(1));
    h.tick(Some(&track), &at(PlayerState::Playing, 90_000, 180_000));
    let queued = queue_of(&h.scrobbler);
    assert_eq!(queued.len(), 1);
    assert_eq!(
        queued[0].timestamp, UNIX_BASE,
        "timestamp is when the play started"
    );
    assert_eq!(queued[0].artist, "Artist");
    assert_eq!(queued[0].track, "Title song");
    assert_eq!(queued[0].album, "Album");
    assert_eq!(queued[0].duration_secs, 180);
    assert_eq!(queued[0].track_number, Some(3));

    h.clock.advance(Duration::from_millis(90_000));
    h.tick(Some(&track), &at(PlayerState::Playing, 180_000, 180_000));
    assert_eq!(
        queue_of(&h.scrobbler).len(),
        1,
        "one play is not queued twice"
    );
}

#[test]
fn thirty_seconds_never_counts_thirty_one_does() {
    let h = Harness::new(None);
    let short = track("short", 30_000);
    h.tick(Some(&short), &at(PlayerState::Playing, 0, 30_000));
    h.clock.advance(Duration::from_secs(30));
    h.tick(Some(&short), &at(PlayerState::Playing, 30_000, 30_000));
    assert!(queue_of(&h.scrobbler).is_empty());

    let barely = track("barely", 30_001);
    h.tick(Some(&barely), &at(PlayerState::Playing, 0, 30_001));
    h.clock.advance(Duration::from_millis(15_001));
    h.tick(Some(&barely), &at(PlayerState::Playing, 15_001, 30_001));
    assert_eq!(queue_of(&h.scrobbler).len(), 1);
}

#[test]
fn ten_minute_track_counts_at_four_minutes() {
    let h = Harness::new(None);
    let track = track("long", 600_000);
    h.tick(Some(&track), &at(PlayerState::Playing, 0, 600_000));
    h.clock.advance(Duration::from_millis(239_999));
    h.tick(Some(&track), &at(PlayerState::Playing, 239_999, 600_000));
    assert!(
        queue_of(&h.scrobbler).is_empty(),
        "4 minutes comes before half of a 10 minute track"
    );
    h.clock.advance(Duration::from_millis(1));
    h.tick(Some(&track), &at(PlayerState::Playing, 240_000, 600_000));
    assert_eq!(queue_of(&h.scrobbler).len(), 1);
}

#[test]
fn pause_does_not_count_and_does_not_double() {
    let h = Harness::new(None);
    let track = track("pause", 180_000);
    h.tick(Some(&track), &at(PlayerState::Playing, 0, 180_000));
    h.clock.advance(Duration::from_secs(40));
    h.tick(Some(&track), &at(PlayerState::Playing, 40_000, 180_000));

    h.clock.advance(Duration::from_secs(10 * 60));
    h.tick(Some(&track), &at(PlayerState::Paused, 40_000, 180_000));
    assert!(queue_of(&h.scrobbler).is_empty());

    h.clock.advance(Duration::from_secs(1));
    h.tick(Some(&track), &at(PlayerState::Playing, 40_000, 180_000));
    h.clock.advance(Duration::from_secs(50));
    h.tick(Some(&track), &at(PlayerState::Playing, 90_000, 180_000));
    assert_eq!(queue_of(&h.scrobbler).len(), 1);
}

#[test]
fn seek_forward_does_not_count_the_skip() {
    let h = Harness::new(None);
    let track = track("seek", 180_000);
    h.tick(Some(&track), &at(PlayerState::Playing, 0, 180_000));
    h.clock.advance(Duration::from_secs(20));
    h.tick(Some(&track), &at(PlayerState::Playing, 20_000, 180_000));

    h.clock.advance(Duration::from_secs(1));
    h.tick(Some(&track), &at(PlayerState::Playing, 100_000, 180_000));
    assert!(
        queue_of(&h.scrobbler).is_empty(),
        "jumping to 100s must not count as 100s played"
    );

    h.clock.advance(Duration::from_secs(70));
    h.tick(Some(&track), &at(PlayerState::Playing, 170_000, 180_000));
    assert_eq!(queue_of(&h.scrobbler).len(), 1);
}

#[test]
fn seek_backward_does_not_double_count() {
    let h = Harness::new(None);
    let track = track("back", 180_000);
    h.tick(Some(&track), &at(PlayerState::Playing, 0, 180_000));
    h.clock.advance(Duration::from_secs(60));
    h.tick(Some(&track), &at(PlayerState::Playing, 60_000, 180_000));

    h.clock.advance(Duration::from_secs(1));
    h.tick(Some(&track), &at(PlayerState::Playing, 0, 180_000));
    h.clock.advance(Duration::from_secs(60));
    h.tick(Some(&track), &at(PlayerState::Playing, 60_000, 180_000));
    assert!(
        queue_of(&h.scrobbler).is_empty(),
        "replaying the first minute must not push the total over half"
    );

    h.clock.advance(Duration::from_secs(30));
    h.tick(Some(&track), &at(PlayerState::Playing, 90_000, 180_000));
    assert_eq!(queue_of(&h.scrobbler).len(), 1);
}

#[test]
fn skip_before_the_threshold_does_not_queue() {
    let h = Harness::new(None);
    let first = track("a", 180_000);
    h.tick(Some(&first), &at(PlayerState::Playing, 0, 180_000));
    h.clock.advance(Duration::from_secs(20));
    h.tick(Some(&first), &at(PlayerState::Playing, 20_000, 180_000));

    let second = track("b", 180_000);
    h.tick(Some(&second), &at(PlayerState::Playing, 0, 180_000));
    assert!(queue_of(&h.scrobbler).is_empty());

    h.clock.advance(Duration::from_secs(90));
    h.tick(Some(&second), &at(PlayerState::Playing, 90_000, 180_000));
    let queued = queue_of(&h.scrobbler);
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].track, "Title b");
}

#[test]
fn repeat_one_counts_again_after_a_full_play() {
    let h = Harness::new(None);
    let track = track("loop", 180_000);
    h.tick(Some(&track), &at(PlayerState::Playing, 0, 180_000));
    h.clock.advance(Duration::from_secs(180));
    h.tick(Some(&track), &at(PlayerState::Playing, 180_000, 180_000));
    assert_eq!(queue_of(&h.scrobbler).len(), 1);

    h.clock.advance(Duration::from_secs(1));
    h.tick(Some(&track), &at(PlayerState::Ended, 180_000, 180_000));
    h.clock.advance(Duration::from_secs(1));
    h.tick(Some(&track), &at(PlayerState::Playing, 0, 180_000));
    assert_eq!(
        queue_of(&h.scrobbler).len(),
        1,
        "restart itself is not a second scrobble"
    );

    h.clock.advance(Duration::from_secs(90));
    h.tick(Some(&track), &at(PlayerState::Playing, 90_000, 180_000));
    let queued = queue_of(&h.scrobbler);
    assert_eq!(queued.len(), 2);
    assert_ne!(queued[0].timestamp, queued[1].timestamp);
}

#[test]
fn stopping_discards_a_partial_play() {
    let h = Harness::new(None);
    let track = track("stop", 180_000);
    h.tick(Some(&track), &at(PlayerState::Playing, 0, 180_000));
    h.clock.advance(Duration::from_secs(20));
    h.tick(Some(&track), &at(PlayerState::Playing, 20_000, 180_000));
    h.tick(None, &at(PlayerState::Idle, 0, 0));
    assert!(queue_of(&h.scrobbler).is_empty());
}

#[test]
fn queue_persists_across_instances_and_dedupes() {
    let path = temp_queue("persist");
    let clock = ManualClock::new(UNIX_BASE);
    let first = scrobbler(None, "http://127.0.0.1:9/2.0/", &path, Arc::clone(&clock));
    let track = track("persist", 180_000);
    first.tick(Some(&track), &at(PlayerState::Playing, 0, 180_000));
    clock.advance(Duration::from_secs(90));
    first.tick(Some(&track), &at(PlayerState::Playing, 90_000, 180_000));
    assert_eq!(queue_of(&first).len(), 1);
    drop(first);

    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains("Title persist"));
    assert!(!text.contains(SECRET));
    assert!(!text.contains(SESSION));
    assert!(!text.contains("api_sig"));

    let restarted_clock = ManualClock::new(UNIX_BASE);
    let second = scrobbler(
        Some(SESSION),
        "http://127.0.0.1:9/2.0/",
        &path,
        Arc::clone(&restarted_clock),
    );
    assert_eq!(
        queue_of(&second).len(),
        1,
        "the queue survives a new handle"
    );

    // Same artist, title, and start timestamp as the persisted item: must not enqueue again.
    second.tick(Some(&track), &at(PlayerState::Playing, 0, 180_000));
    restarted_clock.advance(Duration::from_secs(90));
    second.tick(Some(&track), &at(PlayerState::Playing, 90_000, 180_000));
    assert_eq!(
        queue_of(&second).len(),
        1,
        "a replay with the same start time is deduped"
    );

    let _ = std::fs::remove_file(&path);
}

#[test]
fn corrupt_queue_starts_empty() {
    let path = temp_queue("corrupt");
    std::fs::write(&path, b"not json").unwrap();
    let clock = ManualClock::new(UNIX_BASE);
    let scrobbler = scrobbler(None, "http://127.0.0.1:9/2.0/", &path, clock);
    assert!(queue_of(&scrobbler).is_empty());
    let aside = path.with_extension("json.bad");
    assert_eq!(
        std::fs::read(&aside).unwrap(),
        b"not json",
        "a corrupt queue must be kept aside so the next save cannot erase it"
    );
    assert!(!path.exists());
    let _ = std::fs::remove_file(&aside);
}

// ── fake Last.fm ────────────────────────────────────────────────────────────

#[derive(Clone, Debug)]
struct Recorded {
    method: String,
    path: String,
    body: String,
}

struct FakeLastFm {
    base: String,
    port: u16,
    requests: Arc<Mutex<Vec<Recorded>>>,
    notify: Arc<Condvar>,
    stop: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

impl FakeLastFm {
    fn start(handler: impl Fn(&Recorded) -> (u16, String) + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let notify = Arc::new(Condvar::new());
        let stop = Arc::new(AtomicBool::new(false));
        let handler = Arc::new(handler);
        let requests_bg = Arc::clone(&requests);
        let notify_bg = Arc::clone(&notify);
        let stop_bg = Arc::clone(&stop);
        let join = thread::spawn(move || {
            while !stop_bg.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let handler = Arc::clone(&handler);
                        let requests = Arc::clone(&requests_bg);
                        let notify = Arc::clone(&notify_bg);
                        thread::spawn(move || {
                            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                            if let Some(req) = read_http_request(&stream) {
                                {
                                    let mut guard = requests.lock().unwrap();
                                    guard.push(req.clone());
                                }
                                notify.notify_all();
                                let (status, body) = handler(&req);
                                write_http_response(&stream, status, &body);
                            }
                        });
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            base: format!("http://127.0.0.1:{port}/2.0/"),
            port,
            requests,
            notify,
            stop,
            join: Some(join),
        }
    }

    fn requests(&self) -> Vec<Recorded> {
        self.requests.lock().unwrap().clone()
    }

    fn wait_for(&self, n: usize) -> bool {
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut guard = self.requests.lock().unwrap();
        while guard.len() < n {
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            let (next, result) = self.notify.wait_timeout(guard, deadline - now).unwrap();
            guard = next;
            if result.timed_out() && guard.len() < n {
                return false;
            }
        }
        true
    }
}

impl Drop for FakeLastFm {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = TcpStream::connect(("127.0.0.1", self.port));
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

fn read_http_request(mut stream: &TcpStream) -> Option<Recorded> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let header_end;
    loop {
        let n = stream.read(&mut chunk).ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            header_end = pos + 4;
            break;
        }
        if buf.len() > 1_048_576 {
            return None;
        }
    }
    let header = String::from_utf8_lossy(&buf[..header_end]).to_string();
    let mut lines = header.lines();
    let req_line = lines.next()?;
    let mut parts = req_line.split_whitespace();
    let method = parts.next()?.to_string();
    let path = parts.next()?.to_string();
    let mut content_len = 0usize;
    for line in lines {
        if let Some((key, value)) = line.split_once(':')
            && key.eq_ignore_ascii_case("content-length")
        {
            content_len = value.trim().parse().unwrap_or(0);
        }
    }
    let mut body = buf[header_end..].to_vec();
    while body.len() < content_len {
        let n = stream.read(&mut chunk).ok()?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..n]);
    }
    body.truncate(content_len);
    Some(Recorded {
        method,
        path,
        body: String::from_utf8_lossy(&body).into_owned(),
    })
}

fn write_http_response(mut stream: &TcpStream, status: u16, body: &str) {
    let reason = match status {
        200 => "OK",
        403 => "Forbidden",
        429 => "Too Many Requests",
        _ => "Status",
    };
    let resp = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(resp.as_bytes());
    let _ = stream.flush();
}

fn parse_form(body: &str) -> std::collections::HashMap<String, String> {
    let mut map = std::collections::HashMap::new();
    for pair in body.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        map.insert(percent_decode(key), percent_decode(value));
    }
    map
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                let hex = &input[i + 1..i + 3];
                if let Ok(byte) = u8::from_str_radix(hex, 16) {
                    out.push(byte);
                    i += 3;
                } else {
                    out.push(b'%');
                    i += 1;
                }
            }
            byte => {
                out.push(byte);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn ok_server() -> FakeLastFm {
    FakeLastFm::start(|req| {
        let form = parse_form(&req.body);
        match form.get("method").map(String::as_str) {
            Some("auth.getToken") => (200, r#"{"token":"tok123"}"#.into()),
            Some("auth.getSession") => (
                200,
                r#"{"session":{"name":"rj","key":"SESSIONKEY","subscriber":0}}"#.into(),
            ),
            Some("track.scrobble") => (
                200,
                r#"{"scrobbles":{"@attr":{"accepted":1,"ignored":0}}}"#.into(),
            ),
            Some("track.updateNowPlaying") => (200, r#"{"nowplaying":{}}"#.into()),
            _ => (400, r#"{"error":6,"message":"Invalid parameters"}"#.into()),
        }
    })
}

fn error_body(code: i64) -> String {
    format!(r#"{{"error":{code},"message":"nope"}}"#)
}

#[test]
fn begin_and_finish_auth_round_trip() {
    let server = ok_server();
    let path = temp_queue("auth");
    let clock = ManualClock::new(UNIX_BASE);
    let scrobbler = scrobbler(None, &server.base, &path, clock);
    let (url, token) = scrobbler.begin_auth().unwrap();
    assert_eq!(token, "tok123");
    assert!(url.starts_with("https://www.last.fm/api/auth/?"));
    assert!(url.contains("api_key=testkey"));
    assert!(url.contains("token=tok123"));
    assert!(!url.contains(SECRET));

    let key = scrobbler.finish_auth(&token).unwrap();
    assert_eq!(key, "SESSIONKEY");
    assert_eq!(session_of(&scrobbler).as_deref(), Some("SESSIONKEY"));

    let bodies: Vec<_> = server.requests().into_iter().map(|r| r.body).collect();
    assert!(bodies.iter().all(|body| !body.contains(SECRET)));
    assert!(
        bodies
            .iter()
            .any(|body| body.contains("method=auth.getToken"))
    );
    assert!(
        bodies
            .iter()
            .any(|body| body.contains("method=auth.getSession"))
    );
    let _ = std::fs::remove_file(&path);
}

#[test]
fn json_error_codes_map_through_the_http_client() {
    let cases = [(9, "invalid"), (11, "retry"), (16, "retry"), (29, "rate")];
    for (code, kind) in cases {
        let server = FakeLastFm::start(move |_| (403, error_body(code)));
        let path = temp_queue("err");
        let clock = ManualClock::new(UNIX_BASE);
        let scrobbler = scrobbler(None, &server.base, &path, clock);
        let err = scrobbler.finish_auth("tok").unwrap_err();
        assert!(!err.to_string().contains(SECRET), "{err}");
        assert!(!format!("{err:?}").contains(SECRET));
        match kind {
            "invalid" => assert!(
                matches!(err, ScrobbleError::InvalidSession),
                "{code} -> {err}"
            ),
            "retry" => match err {
                ScrobbleError::Retryable { code: got, .. } => assert_eq!(got, code),
                other => panic!("{code} -> {other}"),
            },
            "rate" => assert!(matches!(err, ScrobbleError::RateLimited), "{code} -> {err}"),
            _ => unreachable!(),
        }
        let _ = std::fs::remove_file(&path);
    }
}

#[test]
fn http_200_with_error_json_is_still_an_error() {
    let server = FakeLastFm::start(|_| {
        (
            200,
            r#"{"error":9,"message":"Invalid session key - Please re-authenticate"}"#.into(),
        )
    });
    let path = temp_queue("http200");
    let clock = ManualClock::new(UNIX_BASE);
    let scrobbler = scrobbler(None, &server.base, &path, clock);
    let err = scrobbler.finish_auth("tok").unwrap_err();
    assert!(matches!(err, ScrobbleError::InvalidSession));
    let _ = std::fs::remove_file(&path);
}

#[test]
fn flush_submits_a_signed_batch_and_clears_the_queue() {
    let server = ok_server();
    let path = temp_queue("flush");
    let clock = ManualClock::new(UNIX_BASE);
    let scrobbler = scrobbler(Some(SESSION), &server.base, &path, Arc::clone(&clock));
    let track = track("flush", 180_000);
    scrobbler.tick(Some(&track), &at(PlayerState::Playing, 0, 180_000));
    clock.advance(Duration::from_secs(90));
    scrobbler.tick(Some(&track), &at(PlayerState::Playing, 90_000, 180_000));
    assert_eq!(queue_of(&scrobbler).len(), 1);

    scrobbler.flush();
    assert!(queue_of(&scrobbler).is_empty());
    let req = &server.requests()[0];
    assert_eq!(req.method, "POST");
    assert!(req.path.contains("/2.0"), "{}", req.path);
    let form = parse_form(&req.body);
    assert_eq!(
        form.get("method").map(String::as_str),
        Some("track.scrobble")
    );
    assert_eq!(form.get("artist[0]").map(String::as_str), Some("Artist"));
    assert_eq!(
        form.get("track[0]").map(String::as_str),
        Some("Title flush")
    );
    assert_eq!(form.get("album[0]").map(String::as_str), Some("Album"));
    let started = UNIX_BASE.to_string();
    assert_eq!(
        form.get("timestamp[0]").map(String::as_str),
        Some(started.as_str())
    );
    assert_eq!(form.get("duration[0]").map(String::as_str), Some("180"));
    assert_eq!(form.get("trackNumber[0]").map(String::as_str), Some("3"));
    assert_eq!(form.get("sk").map(String::as_str), Some(SESSION));
    assert_eq!(form.get("api_key").map(String::as_str), Some("testkey"));
    assert_eq!(form.get("format").map(String::as_str), Some("json"));
    assert!(!req.body.contains(SECRET));

    let without_sig: Vec<(&str, &str)> = form
        .iter()
        .filter(|(key, _)| key.as_str() != "api_sig" && key.as_str() != "format")
        .map(|(key, value)| (key.as_str(), value.as_str()))
        .collect();
    let expected = crate::sign::api_sig(without_sig, SECRET);
    assert_eq!(
        form.get("api_sig").map(String::as_str),
        Some(expected.as_str())
    );
    let _ = std::fs::remove_file(&path);
}

#[test]
fn invalid_session_holds_retries_until_finish_auth() {
    let accept = Arc::new(AtomicBool::new(false));
    let accept_bg = Arc::clone(&accept);
    let server = FakeLastFm::start(move |req| {
        let form = parse_form(&req.body);
        match form.get("method").map(String::as_str) {
            Some("auth.getSession") => (
                200,
                r#"{"session":{"name":"rj","key":"NEWKEY","subscriber":0}}"#.into(),
            ),
            Some("track.scrobble") if !accept_bg.load(Ordering::SeqCst) => (403, error_body(9)),
            Some("track.scrobble") => (
                200,
                r#"{"scrobbles":{"@attr":{"accepted":1,"ignored":0}}}"#.into(),
            ),
            _ => (400, error_body(6)),
        }
    });
    let path = temp_queue("hold");
    let clock = ManualClock::new(UNIX_BASE);
    let scrobbler = scrobbler(Some(SESSION), &server.base, &path, Arc::clone(&clock));
    seed(&scrobbler, 1);
    scrobbler.flush();
    assert_eq!(queue_of(&scrobbler).len(), 1);
    assert_eq!(server.requests().len(), 1);

    clock.advance(Duration::from_secs(3600));
    scrobbler.flush();
    assert_eq!(
        server.requests().len(),
        1,
        "error 9 must not be retried until re-auth"
    );

    accept.store(true, Ordering::SeqCst);
    let key = scrobbler.finish_auth("tok").unwrap();
    assert_eq!(key, "NEWKEY");
    scrobbler.flush();
    assert!(queue_of(&scrobbler).is_empty());
    let _ = std::fs::remove_file(&path);
}

#[test]
fn retryable_and_rate_limit_back_off() {
    for (code, early, later) in [(11_i64, 4_u64, 2_u64), (16, 4, 2), (29, 30, 31)] {
        let hits = Arc::new(AtomicU64::new(0));
        let hits_bg = Arc::clone(&hits);
        let server = FakeLastFm::start(move |_| {
            hits_bg.fetch_add(1, Ordering::SeqCst);
            (403, error_body(code))
        });
        let path = temp_queue("backoff");
        let clock = ManualClock::new(UNIX_BASE);
        let scrobbler = scrobbler(Some(SESSION), &server.base, &path, Arc::clone(&clock));
        seed(&scrobbler, 1);
        scrobbler.flush();
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        assert_eq!(queue_of(&scrobbler).len(), 1);

        clock.advance(Duration::from_secs(early));
        scrobbler.flush();
        assert_eq!(
            hits.load(Ordering::SeqCst),
            1,
            "code {code} still in backoff"
        );

        clock.advance(Duration::from_secs(later));
        scrobbler.flush();
        assert_eq!(
            hits.load(Ordering::SeqCst),
            2,
            "code {code} retries after backoff"
        );
        let _ = std::fs::remove_file(&path);
    }
}

#[test]
fn flush_without_a_session_does_not_hit_the_network() {
    let server = ok_server();
    let path = temp_queue("nosession");
    let clock = ManualClock::new(UNIX_BASE);
    let scrobbler = scrobbler(None, &server.base, &path, clock);
    seed(&scrobbler, 1);
    scrobbler.flush();
    assert!(server.requests().is_empty());
    assert_eq!(queue_of(&scrobbler).len(), 1);
    let _ = std::fs::remove_file(&path);
}

#[test]
fn scrobble_batches_are_capped_at_fifty() {
    let server = ok_server();
    let path = temp_queue("batch");
    let clock = ManualClock::new(UNIX_BASE);
    let scrobbler = scrobbler(Some(SESSION), &server.base, &path, clock);
    seed(&scrobbler, queue::BATCH + 1);
    scrobbler.flush();
    assert!(queue_of(&scrobbler).is_empty());
    let reqs = server.requests();
    assert_eq!(reqs.len(), 2);
    let first = parse_form(&reqs[0].body);
    let second = parse_form(&reqs[1].body);
    assert!(first.contains_key("artist[49]"));
    assert!(!first.contains_key("artist[50]"));
    assert!(second.contains_key("artist[0]"));
    assert!(!second.contains_key("artist[1]"));
    let _ = std::fs::remove_file(&path);
}

#[test]
fn now_playing_is_sent_on_its_own_thread() {
    let server = ok_server();
    let path = temp_queue("np");
    let clock = ManualClock::new(UNIX_BASE);
    let scrobbler = scrobbler(Some(SESSION), &server.base, &path, Arc::clone(&clock));
    let track = track("np", 180_000);
    scrobbler.now_playing(&track);
    scrobbler.now_playing(&track);
    assert!(server.wait_for(1), "now playing request did not arrive");
    thread::sleep(Duration::from_millis(50));
    assert_eq!(server.requests().len(), 1, "the second call is debounced");
    let form = parse_form(&server.requests()[0].body);
    assert_eq!(
        form.get("method").map(String::as_str),
        Some("track.updateNowPlaying")
    );
    assert_eq!(form.get("artist").map(String::as_str), Some("Artist"));
    assert_eq!(form.get("track").map(String::as_str), Some("Title np"));
    assert_eq!(form.get("sk").map(String::as_str), Some(SESSION));
    assert!(!server.requests()[0].body.contains(SECRET));

    clock.advance(Duration::from_secs(31));
    scrobbler.now_playing(&track);
    assert!(server.wait_for(2));
    let _ = std::fs::remove_file(&path);
}

#[test]
fn signed_call_uses_raw_unicode_not_the_secret() {
    let server = ok_server();
    let path = temp_queue("unicode");
    let clock = ManualClock::new(UNIX_BASE);
    let scrobbler = scrobbler(Some(SESSION), &server.base, &path, clock);
    {
        let mut runtime = lock(&scrobbler.inner.runtime);
        queue::push(
            &mut runtime.queue,
            QueuedScrobble::new(
                "Sigur Rós".into(),
                "Hoppípolla".into(),
                "".into(),
                UNIX_BASE,
                0,
                None,
            ),
        );
    }
    scrobbler.flush();
    let form = parse_form(&server.requests()[0].body);
    assert_eq!(form.get("artist[0]").map(String::as_str), Some("Sigur Rós"));
    assert!(!server.requests()[0].body.contains(SECRET));
    let without_sig: Vec<(&str, &str)> = form
        .iter()
        .filter(|(key, _)| key.as_str() != "api_sig" && key.as_str() != "format")
        .map(|(key, value)| (key.as_str(), value.as_str()))
        .collect();
    assert_eq!(
        form.get("api_sig").map(String::as_str),
        Some(crate::sign::api_sig(without_sig, SECRET).as_str())
    );
    let _ = std::fs::remove_file(&path);
}

fn seed(scrobbler: &Scrobbler, n: usize) {
    let mut runtime = lock(&scrobbler.inner.runtime);
    for i in 0..n {
        let timestamp = UNIX_BASE + i as u64;
        queue::push(
            &mut runtime.queue,
            QueuedScrobble::new(
                "Artist".into(),
                format!("Track {i}"),
                "Album".into(),
                timestamp,
                180,
                Some(1),
            ),
        );
    }
    queue::save(&scrobbler.inner.queue_path, &runtime.queue).unwrap();
}

#[test]
fn threshold_helper_matches_the_lastfm_rule() {
    assert_eq!(crate::play::threshold_ms(30_000), None);
    assert_eq!(crate::play::threshold_ms(30_001), Some(15_001));
    assert_eq!(crate::play::threshold_ms(180_000), Some(90_000));
    assert_eq!(crate::play::threshold_ms(600_000), Some(240_000));
    assert!(!crate::play::played_enough(180_000, 89_999));
    assert!(crate::play::played_enough(180_000, 90_000));
}

#[test]
fn track_matches_key_handles_id_and_fallback_keys() {
    let with_id = track("abc", 180_000);
    let key = crate::play::track_key(&with_id);
    assert!(crate::play::track_matches_key(&with_id, &key));
    assert!(!crate::play::track_matches_key(&with_id, "other"));

    let mut no_id = track("", 180_000);
    no_id.artist = "Sigur Rós".into();
    no_id.title = "Hoppípolla".into();
    no_id.album = "Takk...".into();
    let fallback_key = crate::play::track_key(&no_id);
    assert!(crate::play::track_matches_key(&no_id, &fallback_key));
    assert!(!crate::play::track_matches_key(
        &no_id,
        "Sigur Rós\u{1}Other\u{1}Takk..."
    ));
}

#[test]
fn finish_auth_skips_queue_write_when_backoff_is_clean() {
    let server = ok_server();
    let path = temp_queue("no_noop_save");
    let _ = std::fs::remove_file(&path);
    let clock = ManualClock::new(UNIX_BASE);
    let scrobbler = scrobbler(None, &server.base, &path, clock);
    let key = scrobbler.finish_auth("tok123").unwrap();
    assert_eq!(key, "SESSIONKEY");
    assert!(
        !path.exists(),
        "finish_auth should not write an empty queue file when backoff is already zero"
    );
}

#[test]
fn shared_tracker_delivers_only_scrobbles_to_lastfm() {
    use lyra_core::play::{PlayEvent, PlaySink, PlayTracker};
    let mut h = Harness::new(None);
    let mut tracker = PlayTracker::default();
    let song = track("shared", 180_000);
    let start = Instant::now();
    for sec in [0, 30, 90] {
        let status = at(PlayerState::Playing, sec * 1000, song.duration_ms);
        let at = (UNIX_BASE + sec) * 1000;
        let events = tracker.observe(&song, &status, start + Duration::from_secs(sec), at);
        if sec == 30 {
            assert_eq!(events, [PlayEvent::HistoryDue]);
        }
        h.scrobbler.on_play_events(&song, &status, at, &events);
        assert_eq!(queue_of(&h.scrobbler).len(), usize::from(sec == 90));
    }
}

#[test]
fn accessors_sign_out_and_finish_auth_with_user() {
    let server = ok_server();
    let path = temp_queue("accessors");
    let clock = ManualClock::new(UNIX_BASE);
    let scrobbler = scrobbler(None, &server.base, &path, clock);

    assert!(!scrobbler.is_signed_in());
    assert!(!scrobbler.session_invalid());
    assert_eq!(scrobbler.queued_count(), 0);
    assert_eq!(scrobbler.config().api_key, "testkey");

    let session = scrobbler.finish_auth_with_user("tok123").unwrap();
    assert_eq!(session.key, "SESSIONKEY");
    assert_eq!(session.username.as_deref(), Some("rj"));
    let shown = format!("{session:?}");
    assert!(!shown.contains("SESSIONKEY"));
    assert!(shown.contains("rj"));
    assert!(scrobbler.is_signed_in());
    assert!(!scrobbler.session_invalid());

    seed(&scrobbler, 2);
    assert_eq!(scrobbler.queued_count(), 2);

    {
        let mut runtime = lock(&scrobbler.inner.runtime);
        runtime.session_invalid = true;
    }
    assert!(scrobbler.session_invalid());

    scrobbler.sign_out();
    assert!(!scrobbler.is_signed_in());
    assert!(!scrobbler.session_invalid());
    assert_eq!(
        scrobbler.queued_count(),
        0,
        "sign_out clears queued scrobbles so they are never submitted to a different user"
    );
    assert!(
        !path.exists(),
        "sign_out removes the persisted queue file from disk"
    );
    let _ = std::fs::remove_file(&path);
}

#[test]
fn flush_now_bypasses_backoff_but_respects_invalid_session() {
    let fail = Arc::new(AtomicBool::new(true));
    let fail_bg = Arc::clone(&fail);
    let server = FakeLastFm::start(move |_| {
        if fail_bg.load(Ordering::SeqCst) {
            (403, error_body(16))
        } else {
            (
                200,
                r#"{"scrobbles":{"@attr":{"accepted":1,"ignored":0}}}"#.into(),
            )
        }
    });
    let path = temp_queue("flush_now");
    let clock = ManualClock::new(UNIX_BASE);
    let scrobbler = scrobbler(Some(SESSION), &server.base, &path, Arc::clone(&clock));
    seed(&scrobbler, 1);

    // First flush fails with retryable code 16 and installs backoff.
    scrobbler.flush();
    assert_eq!(scrobbler.queued_count(), 1);
    assert_eq!(server.requests().len(), 1);

    // Regular flush during backoff does not retry.
    fail.store(false, Ordering::SeqCst);
    scrobbler.flush();
    assert_eq!(scrobbler.queued_count(), 1);
    assert_eq!(server.requests().len(), 1);

    // Explicit flush_now bypasses backoff and drains the queue immediately.
    scrobbler.flush_now();
    assert_eq!(scrobbler.queued_count(), 0);
    assert_eq!(server.requests().len(), 2);

    // Invalid session still blocks flush_now until re-auth.
    seed(&scrobbler, 1);
    lock(&scrobbler.inner.runtime).session_invalid = true;
    scrobbler.flush_now();
    assert_eq!(scrobbler.queued_count(), 1);
    assert_eq!(server.requests().len(), 2);

    let _ = std::fs::remove_file(&path);
}

#[test]
fn with_queue_path_uses_custom_queue_file() {
    let path = temp_queue("custom_path");
    let scrobbler = Scrobbler::with_queue_path(config(), Some(SESSION.into()), path.clone());
    assert!(scrobbler.is_signed_in());
    assert_eq!(scrobbler.queued_count(), 0);
    let _ = std::fs::remove_file(&path);
}

#[test]
fn https_only_rejects_plain_http_and_max_redirects_blocks_redirects() {
    // 1. Production agent enforces https_only(true), refusing plain HTTP before touching the wire.
    let server = ok_server();
    let err = crate::client::agent_https_only()
        .post(&server.base)
        .send_form([("method", "auth.getToken")])
        .unwrap_err();
    assert!(
        matches!(err, ureq::Error::RequireHttpsOnly(_)),
        "expected RequireHttpsOnly, got {err:?}"
    );
    assert!(
        server.requests().is_empty(),
        "https_only agent must not connect to plain HTTP endpoint"
    );

    // 2. max_redirects(0) never follows HTTP 302 redirects to another host/endpoint.
    let target = ok_server();
    let target_url = target.base.clone();
    let redirector = TcpListener::bind("127.0.0.1:0").unwrap();
    let redir_port = redirector.local_addr().unwrap().port();
    let redir_join = thread::spawn(move || {
        if let Ok((mut stream, _)) = redirector.accept() {
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let _ = read_http_request(&stream);
            let resp = format!(
                "HTTP/1.1 302 Found\r\nLocation: {target_url}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.flush();
        }
    });
    let path = temp_queue("redirect");
    let clock = ManualClock::new(UNIX_BASE);
    let scrobbler = scrobbler(
        None,
        &format!("http://127.0.0.1:{redir_port}/2.0/"),
        &path,
        clock,
    );
    let err = scrobbler.begin_auth().unwrap_err();
    assert!(
        matches!(err, ScrobbleError::Network(_)),
        "expected Network error on 302 redirect, got {err:?}"
    );
    assert!(
        target.requests().is_empty(),
        "redirect target must never receive a request when max_redirects(0)"
    );
    let _ = redir_join.join();
    let _ = std::fs::remove_file(&path);
}

#[test]
fn sign_out_prevents_previous_users_queue_from_submitting_to_next_user() {
    let server = ok_server();
    let path = temp_queue("cross_user");
    let clock = ManualClock::new(UNIX_BASE);

    // User A queues plays and signs out before flushing.
    let user_a = scrobbler(
        Some("USER_A_SESSION"),
        &server.base,
        &path,
        Arc::clone(&clock),
    );
    seed(&user_a, 3);
    assert_eq!(user_a.queued_count(), 3);
    assert!(path.exists());
    user_a.sign_out();
    assert_eq!(user_a.queued_count(), 0);
    assert!(!path.exists());
    drop(user_a);

    // User B signs in later using the same queue file and flushes.
    let user_b = scrobbler(Some("USER_B_SESSION"), &server.base, &path, clock);
    assert_eq!(user_b.queued_count(), 0);
    user_b.flush();
    assert!(
        server.requests().is_empty(),
        "User A's queued scrobbles must NEVER be submitted to User B"
    );
}

#[test]
fn permanent_error_6_drops_bad_batch_and_flushes_remaining_queue() {
    let calls = Arc::new(AtomicU64::new(0));
    let calls_bg = Arc::clone(&calls);
    let server = FakeLastFm::start(move |_| {
        let n = calls_bg.fetch_add(1, Ordering::SeqCst);
        if n == 0 {
            (400, error_body(6))
        } else {
            (
                200,
                r#"{"scrobbles":{"@attr":{"accepted":1,"ignored":0}}}"#.into(),
            )
        }
    });
    let path = temp_queue("err6");
    let clock = ManualClock::new(UNIX_BASE);
    let scrobbler = scrobbler(Some(SESSION), &server.base, &path, clock);
    seed(&scrobbler, queue::BATCH + 1);

    scrobbler.flush();
    assert_eq!(
        calls.load(Ordering::SeqCst),
        2,
        "batch 1 dropped on error 6 and batch 2 submitted immediately"
    );
    assert_eq!(scrobbler.queued_count(), 0);
    assert_eq!(scrobbler.accepted_count(), 1);
    let _ = std::fs::remove_file(&path);
}

#[test]
fn permanent_api_key_errors_halt_retries_and_surface_error() {
    for code in [10_i64, 13, 26] {
        let hits = Arc::new(AtomicU64::new(0));
        let hits_bg = Arc::clone(&hits);
        let server = FakeLastFm::start(move |_| {
            hits_bg.fetch_add(1, Ordering::SeqCst);
            (403, error_body(code))
        });
        let path = temp_queue("perm_key");
        let clock = ManualClock::new(UNIX_BASE);
        let scrobbler = scrobbler(Some(SESSION), &server.base, &path, Arc::clone(&clock));
        seed(&scrobbler, 1);

        scrobbler.flush();
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        let perm = scrobbler
            .permanent_error()
            .unwrap_or_else(|| panic!("expected permanent_error for code {code}"));
        assert!(perm.contains(&code.to_string()), "got: {perm}");

        // Advancing time or calling flush_now must NOT retry permanently rejected API keys forever.
        clock.advance(Duration::from_secs(3600));
        scrobbler.flush();
        scrobbler.flush_now();
        assert_eq!(
            hits.load(Ordering::SeqCst),
            1,
            "code {code} must not keep retrying"
        );
        let _ = std::fs::remove_file(&path);
    }
}

#[test]
fn stale_session_flush_cannot_invalidate_newer_session() {
    let (old_arrived_tx, old_arrived_rx) = std::sync::mpsc::channel::<()>();
    let (release_old_tx, release_old_rx) = std::sync::mpsc::channel::<()>();
    let old_arrived_tx = Mutex::new(Some(old_arrived_tx));
    let release_old_rx = Mutex::new(release_old_rx);

    let server = FakeLastFm::start(move |req| {
        let form = parse_form(&req.body);
        match form.get("method").map(String::as_str) {
            Some("auth.getSession") => (
                200,
                r#"{"session":{"name":"rj","key":"NEW_SESSION","subscriber":0}}"#.into(),
            ),
            Some("track.scrobble") => {
                if form.get("sk").map(String::as_str) == Some("OLD_SESSION") {
                    if let Some(tx) = old_arrived_tx.lock().unwrap().take() {
                        let _ = tx.send(());
                    }
                    let _ = release_old_rx
                        .lock()
                        .unwrap()
                        .recv_timeout(Duration::from_secs(5));
                    (403, error_body(9))
                } else {
                    (
                        200,
                        r#"{"scrobbles":{"@attr":{"accepted":1,"ignored":0}}}"#.into(),
                    )
                }
            }
            _ => (400, error_body(6)),
        }
    });

    let path = temp_queue("stale_session");
    let clock = ManualClock::new(UNIX_BASE);
    let scrobbler = scrobbler(Some("OLD_SESSION"), &server.base, &path, clock);
    seed(&scrobbler, 1);

    let bg = scrobbler.clone();
    let flush_thread = thread::spawn(move || bg.flush());

    // Wait until the OLD_SESSION flush is in flight on the fake server.
    old_arrived_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("old flush did not reach server");

    // Re-authenticate with a brand-new session key while OLD_SESSION is still in flight.
    let new_key = scrobbler.finish_auth("tok_new").unwrap();
    assert_eq!(new_key, "NEW_SESSION");

    // Release OLD_SESSION so it receives error 9 (InvalidSession).
    let _ = release_old_tx.send(());
    flush_thread.join().unwrap();

    // The stale error 9 from OLD_SESSION MUST NOT invalidate NEW_SESSION!
    assert!(
        !scrobbler.session_invalid(),
        "flush using OLD_SESSION must not invalidate NEW_SESSION"
    );
    scrobbler.flush();
    assert_eq!(scrobbler.queued_count(), 0);
    assert_eq!(scrobbler.accepted_count(), 1);
    let _ = std::fs::remove_file(&path);
}

#[test]
fn ignored_scrobble_responses_are_tracked_instead_of_discarded() {
    let calls = Arc::new(AtomicU64::new(0));
    let calls_bg = Arc::clone(&calls);
    let server = FakeLastFm::start(move |_| {
        let n = calls_bg.fetch_add(1, Ordering::SeqCst);
        if n == 0 {
            // Single-scrobble response with stringified @attr counts and object `scrobble`.
            (
                200,
                r##"{"scrobbles":{"@attr":{"accepted":"0","ignored":"1"},"scrobble":{"ignoredMessage":{"code":"1","#text":"Artist was ignored"}}}}"##.into(),
            )
        } else {
            // Batch-scrobble response with array `scrobble`.
            (
                200,
                r##"{"scrobbles":{"@attr":{"accepted":1,"ignored":1},"scrobble":[{"ignoredMessage":{"code":"0","#text":""}},{"ignoredMessage":{"code":"3","#text":"Timestamp was too old"}}]}}"##.into(),
            )
        }
    });

    let path = temp_queue("ignored");
    let clock = ManualClock::new(UNIX_BASE);
    let scrobbler = scrobbler(Some(SESSION), &server.base, &path, clock);

    seed(&scrobbler, 1);
    scrobbler.flush();
    assert_eq!(scrobbler.queued_count(), 0);
    assert_eq!(scrobbler.accepted_count(), 0);
    assert_eq!(scrobbler.ignored_count(), 1);

    seed(&scrobbler, 2);
    scrobbler.flush();
    assert_eq!(scrobbler.queued_count(), 0);
    assert_eq!(scrobbler.accepted_count(), 1);
    assert_eq!(scrobbler.ignored_count(), 2);
    let _ = std::fs::remove_file(&path);
}
