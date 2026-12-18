//! Last.fm API 2.0 request signatures.
//!
//! <https://www.last.fm/api/authspec>: sort parameters by name, concatenate `name` + `value`
//! (UTF-8, not URL-encoded), append the secret, MD5. `format`, `callback`, and `api_sig` are
//! excluded. The concatenated string ends with the API secret — never log it.

use md5::{Digest, Md5};

/// Hex MD5 of a finalized digest.
fn format_digest(digest: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(digest.len() * 2);
    for &byte in digest {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

/// Signature for `params`. Values are the raw strings, not the form-encoded body.
/// Feeds the MD5 hasher directly so the secret is never concatenated into a heap string.
pub(crate) fn api_sig<'a>(
    params: impl IntoIterator<Item = (&'a str, &'a str)>,
    secret: &str,
) -> String {
    let mut pairs: Vec<(&str, &str)> = params
        .into_iter()
        .filter(|(key, _)| !matches!(*key, "format" | "callback" | "api_sig"))
        .collect();
    pairs.sort_unstable_by(|a, b| a.0.cmp(b.0));
    let mut hasher = Md5::new();
    for (key, value) in pairs {
        hasher.update(key.as_bytes());
        hasher.update(value.as_bytes());
    }
    hasher.update(secret.as_bytes());
    let digest = hasher.finalize();
    format_digest(&digest)
}

#[cfg(test)]
mod tests {
    use super::api_sig;

    /// Last.fm's documented example:
    /// `md5("api_keyxxxxxxxxmethodauth.getSessiontokenxxxxxxxmysecret")`.
    #[test]
    fn documented_example() {
        let sig = api_sig(
            [
                ("api_key", "xxxxxxxx"),
                ("method", "auth.getSession"),
                ("token", "xxxxxxx"),
            ],
            "mysecret",
        );
        assert_eq!(sig, "68afb32bee072407a63b6c41f3e1e2b4");
    }

    #[test]
    fn order_does_not_matter_and_format_is_excluded() {
        let shuffled = api_sig(
            [
                ("token", "xxxxxxx"),
                ("format", "json"),
                ("method", "auth.getSession"),
                ("callback", "ignored"),
                ("api_sig", "not-this"),
                ("api_key", "xxxxxxxx"),
            ],
            "mysecret",
        );
        assert_eq!(shuffled, "68afb32bee072407a63b6c41f3e1e2b4");
    }

    #[test]
    fn signs_raw_utf8_not_percent_encoding() {
        let raw = api_sig(
            [
                ("api_key", "k"),
                ("artist", "Sigur Rós"),
                ("method", "track.scrobble"),
            ],
            "secret",
        );
        let encoded = api_sig(
            [
                ("api_key", "k"),
                ("artist", "Sigur%20R%C3%B3s"),
                ("method", "track.scrobble"),
            ],
            "secret",
        );
        assert_ne!(raw, encoded);
        assert_eq!(raw.len(), 32);
    }
}
