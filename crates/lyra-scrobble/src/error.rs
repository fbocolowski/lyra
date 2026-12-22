//! Last.fm JSON error codes, mapped to [`ScrobbleError`].
//!
//! Codes the queue cares about: 9 (invalid session — do not retry until re-auth),
//! 11 and 16 (temporary, retry with backoff), 29 (rate limit, longer backoff).

use serde_json::Value;

/// Failure from a Last.fm call or the local queue file.
///
/// Display and Debug never include the session key, API secret, or request signature.
#[derive(Debug, thiserror::Error)]
pub enum ScrobbleError {
    /// Last.fm error 9. The stored session key was rejected; call [`crate::Scrobbler::finish_auth`].
    #[error("invalid session")]
    InvalidSession,
    /// Last.fm error 29, or HTTP 429. The queued scrobbles are kept.
    #[error("rate limited")]
    RateLimited,
    /// Last.fm errors 11 and 16. Safe to retry.
    #[error("last.fm temporarily unavailable ({code})")]
    Retryable { code: i64, message: String },
    /// Any other Last.fm `error` code (bad key, bad signature, missing parameter, …).
    #[error("last.fm api error {code}: {message}")]
    Api { code: i64, message: String },
    /// Transport failure. The queue is kept.
    #[error("network: {0}")]
    Network(String),
    /// The offline queue file could not be read or written.
    #[error("io: {0}")]
    Io(String),
    /// A response we could not interpret, or a caller mistake (empty token).
    #[error("{0}")]
    Other(String),
}

pub(crate) fn from_api(code: i64, message: String) -> ScrobbleError {
    match code {
        9 => ScrobbleError::InvalidSession,
        11 | 16 => ScrobbleError::Retryable { code, message },
        29 => ScrobbleError::RateLimited,
        _ => ScrobbleError::Api { code, message },
    }
}

/// Parse a Last.fm `format=json` body. An `error` field fails the call even on HTTP 200.
pub(crate) fn parse_response(status: u16, body: &str) -> Result<Value, ScrobbleError> {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return Err(status_only(status));
    }
    let value: Value = match serde_json::from_str(trimmed) {
        Ok(value) => value,
        Err(_) => return Err(status_only(status)),
    };
    if let Some(code) = error_code(&value) {
        let message = value
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        return Err(from_api(code, message));
    }
    if !(200..300).contains(&status) {
        return Err(status_only(status));
    }
    Ok(value)
}

fn error_code(value: &Value) -> Option<i64> {
    let code = value.get("error")?;
    code.as_i64()
        .or_else(|| code.as_u64().and_then(|n| i64::try_from(n).ok()))
        .or_else(|| code.as_str().and_then(|s| s.parse().ok()))
}

fn status_only(status: u16) -> ScrobbleError {
    match status {
        429 => ScrobbleError::RateLimited,
        code if (200..300).contains(&code) => ScrobbleError::Other("invalid JSON response".into()),
        code => ScrobbleError::Network(format!("HTTP {code}")),
    }
}

pub(crate) enum FailureDisposition {
    /// Last.fm error 9 — hold retries for this session until re-auth.
    InvalidSession,
    /// Last.fm error 6 — permanent bad parameters for this payload; drop batch so queue isn't blocked.
    DropBatch,
    /// Last.fm errors 10, 13, 26 — permanent API key/signature problem; halt retries and surface error.
    PermanentKeyError,
    /// Transient network/service/rate-limit error — keep batch and retry with exponential backoff.
    Retry { rate_limited: bool },
}

pub(crate) fn disposition(err: &ScrobbleError) -> FailureDisposition {
    match err {
        ScrobbleError::InvalidSession => FailureDisposition::InvalidSession,
        ScrobbleError::RateLimited => FailureDisposition::Retry { rate_limited: true },
        ScrobbleError::Api { code: 6, .. } => FailureDisposition::DropBatch,
        ScrobbleError::Api {
            code: 10 | 13 | 26, ..
        } => FailureDisposition::PermanentKeyError,
        _ => FailureDisposition::Retry {
            rate_limited: false,
        },
    }
}
