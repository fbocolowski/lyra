//! Blocking Last.fm API 2.0 client. Write methods are signed POSTs.
//!
//! The request body carries `api_sig` and `sk`. Neither is logged, and neither is the secret
//! used to build the signature.

use std::borrow::Cow;
use std::time::Duration;

use serde_json::Value;

use crate::error::{self, ScrobbleError};
use crate::queue::QueuedScrobble;
use crate::sign;

pub(crate) const DEFAULT_API_BASE: &str = "https://ws.audioscrobbler.com/2.0/";
const AUTH_URL: &str = "https://www.last.fm/api/auth/";
const USER_AGENT: &str = "Lyra/0.1";
const BODY_LIMIT: u64 = 1_048_576;

pub(crate) struct Client {
    agent: ureq::Agent,
    api_base: String,
    api_key: String,
    api_secret: String,
}

pub(crate) struct NowPlaying {
    pub artist: String,
    pub track: String,
    pub album: String,
    pub duration_secs: u32,
    pub track_number: Option<u32>,
}

/// Summary parsed from a `track.scrobble` JSON response (`@attr` + `ignoredMessage`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ScrobbleReport {
    pub accepted: u64,
    pub ignored: u64,
    pub ignored_reasons: Vec<String>,
}

type Param<'a> = (Cow<'a, str>, Cow<'a, str>);

impl Client {
    pub(crate) fn new(api_base: String, api_key: String, api_secret: String) -> Self {
        let https_only = requires_https(&api_base);
        Self {
            agent: agent(https_only),
            api_base,
            api_key,
            api_secret,
        }
    }

    pub(crate) fn get_token(&self) -> Result<String, ScrobbleError> {
        let value = self.post("auth.getToken", Vec::with_capacity(4))?;
        value
            .get("token")
            .and_then(Value::as_str)
            .filter(|token| !token.is_empty())
            .map(str::to_string)
            .ok_or_else(|| ScrobbleError::Other("auth token missing".into()))
    }

    pub(crate) fn get_session_with_user(
        &self,
        token: &str,
    ) -> Result<(String, Option<String>), ScrobbleError> {
        let params = vec![(Cow::Borrowed("token"), Cow::Borrowed(token))];
        let value = self.post("auth.getSession", params)?;
        let key = value
            .pointer("/session/key")
            .and_then(Value::as_str)
            .filter(|key| !key.is_empty())
            .map(str::to_string)
            .ok_or_else(|| ScrobbleError::Other("session key missing".into()))?;
        let username = value
            .pointer("/session/name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_string);
        Ok((key, username))
    }

    pub(crate) fn update_now_playing(
        &self,
        session_key: &str,
        track: &NowPlaying,
    ) -> Result<(), ScrobbleError> {
        let mut params: Vec<Param<'_>> = Vec::with_capacity(10);
        params.push((Cow::Borrowed("sk"), Cow::Borrowed(session_key)));
        params.push((Cow::Borrowed("artist"), Cow::Borrowed(&track.artist)));
        params.push((Cow::Borrowed("track"), Cow::Borrowed(&track.track)));
        if !track.album.is_empty() {
            params.push((Cow::Borrowed("album"), Cow::Borrowed(&track.album)));
        }
        if track.duration_secs > 0 {
            params.push((
                Cow::Borrowed("duration"),
                Cow::Owned(track.duration_secs.to_string()),
            ));
        }
        if let Some(number) = track.track_number {
            params.push((Cow::Borrowed("trackNumber"), Cow::Owned(number.to_string())));
        }
        self.post("track.updateNowPlaying", params).map(|_| ())
    }

    pub(crate) fn scrobble(
        &self,
        session_key: &str,
        batch: &[QueuedScrobble],
    ) -> Result<ScrobbleReport, ScrobbleError> {
        let mut params: Vec<Param<'_>> = Vec::with_capacity(batch.len() * 6 + 5);
        params.push((Cow::Borrowed("sk"), Cow::Borrowed(session_key)));
        for (i, item) in batch.iter().enumerate() {
            params.push((
                Cow::Owned(format!("artist[{i}]")),
                Cow::Borrowed(&item.artist),
            ));
            params.push((
                Cow::Owned(format!("track[{i}]")),
                Cow::Borrowed(&item.track),
            ));
            params.push((
                Cow::Owned(format!("timestamp[{i}]")),
                Cow::Owned(item.timestamp.to_string()),
            ));
            if !item.album.is_empty() {
                params.push((
                    Cow::Owned(format!("album[{i}]")),
                    Cow::Borrowed(&item.album),
                ));
            }
            if item.duration_secs > 0 {
                params.push((
                    Cow::Owned(format!("duration[{i}]")),
                    Cow::Owned(item.duration_secs.to_string()),
                ));
            }
            if let Some(number) = item.track_number {
                params.push((
                    Cow::Owned(format!("trackNumber[{i}]")),
                    Cow::Owned(number.to_string()),
                ));
            }
        }
        let value = self.post("track.scrobble", params)?;
        Ok(parse_scrobble_report(&value))
    }

    fn post<'a>(
        &'a self,
        method: &'static str,
        mut params: Vec<Param<'a>>,
    ) -> Result<Value, ScrobbleError> {
        log::debug!("last.fm {method}");
        params.push((Cow::Borrowed("method"), Cow::Borrowed(method)));
        params.push((Cow::Borrowed("api_key"), Cow::Borrowed(&self.api_key)));
        let sig = sign::api_sig(
            params.iter().map(|(k, v)| (k.as_ref(), v.as_ref())),
            &self.api_secret,
        );
        params.push((Cow::Borrowed("api_sig"), Cow::Owned(sig)));
        params.push((Cow::Borrowed("format"), Cow::Borrowed("json")));
        let mut response = self
            .agent
            .post(&self.api_base)
            .header("User-Agent", USER_AGENT)
            .header("Accept", "application/json")
            .send_form(params.iter().map(|(k, v)| (k.as_ref(), v.as_ref())))
            .map_err(map_ureq)?;
        let status = response.status().as_u16();
        let body = response
            .body_mut()
            .with_config()
            .limit(BODY_LIMIT)
            .read_to_string()
            .map_err(map_ureq)?;
        error::parse_response(status, &body)
    }
}

fn parse_ureq_proxy(url: &str, no_proxy: &[String]) -> Option<ureq::Proxy> {
    let base = ureq::Proxy::new(url).ok()?;
    if no_proxy.is_empty() {
        return Some(base);
    }
    let mut builder = ureq::Proxy::builder(base.protocol())
        .host(base.host())
        .port(base.port())
        .resolve_target(base.resolve_target());
    if let Some(user) = base.username() {
        builder = builder.username(user);
        if let Some(pass) = base.password() {
            builder = builder.password(pass);
        }
    } else if let Some(pass) = base.password() {
        builder = builder.username("").password(pass);
    }
    for entry in no_proxy {
        builder = builder.no_proxy(entry);
    }
    builder.build().ok()
}

fn env_proxy() -> Option<ureq::Proxy> {
    match lyra_core::proxy::resolve_env_with(parse_ureq_proxy) {
        lyra_core::proxy::EnvProxyOutcome::Proxy(resolved) => Some(resolved.proxy),
        lyra_core::proxy::EnvProxyOutcome::Invalid { source_var } => {
            log::warn!("ignoring invalid proxy URL in {source_var}");
            None
        }
        lyra_core::proxy::EnvProxyOutcome::None => None,
    }
}

fn parse_json_u64(val: Option<&Value>) -> u64 {
    let Some(val) = val else {
        return 0;
    };
    val.as_u64()
        .or_else(|| val.as_str().and_then(|s| s.trim().parse().ok()))
        .unwrap_or(0)
}

fn collect_ignored_reason(item: &Value, reasons: &mut Vec<String>) {
    let Some(msg) = item.get("ignoredMessage") else {
        return;
    };
    let code = parse_json_u64(msg.get("code"));
    if code == 0 {
        return;
    }
    let text = msg
        .get("#text")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    if text.is_empty() {
        reasons.push(format!("code {code}"));
    } else {
        reasons.push(format!("code {code}: {text}"));
    }
}

fn parse_scrobble_report(value: &Value) -> ScrobbleReport {
    let accepted = parse_json_u64(value.pointer("/scrobbles/@attr/accepted"));
    let attr_ignored = parse_json_u64(value.pointer("/scrobbles/@attr/ignored"));
    let mut ignored_reasons = Vec::new();
    match value.pointer("/scrobbles/scrobble") {
        Some(Value::Array(items)) => {
            for item in items {
                collect_ignored_reason(item, &mut ignored_reasons);
            }
        }
        Some(obj @ Value::Object(_)) => {
            collect_ignored_reason(obj, &mut ignored_reasons);
        }
        _ => {}
    }
    let ignored = attr_ignored.max(ignored_reasons.len() as u64);
    ScrobbleReport {
        accepted,
        ignored,
        ignored_reasons,
    }
}

fn requires_https(api_base: &str) -> bool {
    #[cfg(test)]
    {
        !api_base.starts_with("http://127.0.0.1:")
    }
    #[cfg(not(test))]
    {
        let _ = api_base;
        true
    }
}

fn agent(https_only: bool) -> ureq::Agent {
    ureq::Agent::config_builder()
        .https_only(https_only)
        .max_redirects(0)
        .proxy(env_proxy())
        .timeout_resolve(Some(Duration::from_secs(4)))
        .timeout_connect(Some(Duration::from_secs(4)))
        .timeout_send_request(Some(Duration::from_secs(10)))
        .timeout_recv_response(Some(Duration::from_secs(12)))
        .timeout_global(Some(Duration::from_secs(20)))
        .http_status_as_error(false)
        .build()
        .into()
}

#[cfg(test)]
pub(crate) fn agent_https_only() -> ureq::Agent {
    agent(true)
}

fn map_ureq(err: ureq::Error) -> ScrobbleError {
    // ureq's Display is the URL plus the I/O error. Secrets live in the POST body, not the URL.
    ScrobbleError::Network(err.to_string())
}

pub(crate) fn auth_url(api_key: &str, token: &str) -> String {
    format!(
        "{AUTH_URL}?api_key={}&token={}",
        percent_encode(api_key),
        percent_encode(token)
    )
}

fn percent_encode(value: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char);
            }
            _ => {
                out.push('%');
                out.push(HEX[(byte >> 4) as usize] as char);
                out.push(HEX[(byte & 0x0f) as usize] as char);
            }
        }
    }
    out
}
