//! Environment-variable proxy resolution shared by all HTTP clients in Lyra.
//!
//! `ureq::Proxy::try_from_env()` checks `ALL_PROXY` before `HTTPS_PROXY` and `HTTP_PROXY`.
//! Common Linux proxy tools (Nekoray, Clash, V2Ray, KDE/GNOME system proxy) export all three
//! with an HTTP proxy in `HTTPS_PROXY`/`HTTP_PROXY` and `socks://…` in `ALL_PROXY`, which
//! caused `ureq` to pick `ALL_PROXY` first.
//!
//! This module resolves proxies in standard protocol-specific order:
//! `HTTPS_PROXY`, `https_proxy`, `HTTP_PROXY`, `http_proxy`, `ALL_PROXY`, `all_proxy`,
//! normalizes bare `socks://` to `socks5h://` (SOCKS5 with proxy-side DNS resolution),
//! and parses `NO_PROXY` / `no_proxy` bypass rules cleanly.

use std::net::Ipv6Addr;

/// Environment variables checked for a proxy URL, in precedence order.
///
/// Protocol-specific `HTTPS_PROXY` / `HTTP_PROXY` take precedence over catch-all `ALL_PROXY`.
pub const PROXY_ENV_VARS: &[&str] = &[
    "HTTPS_PROXY",
    "https_proxy",
    "HTTP_PROXY",
    "http_proxy",
    "ALL_PROXY",
    "all_proxy",
];

/// Environment variables checked for proxy bypass rules, in precedence order.
pub const NO_PROXY_ENV_VARS: &[&str] = &["NO_PROXY", "no_proxy"];

/// A resolved proxy from the environment along with the variable that provided it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedProxy<P> {
    /// Environment variable name (e.g. `"HTTPS_PROXY"` or `"ALL_PROXY"`).
    pub source_var: &'static str,
    /// Normalized proxy URL passed to the HTTP client parser.
    pub normalized_url: String,
    /// Parsed proxy value built by the caller's HTTP client.
    pub proxy: P,
}

/// Outcome of resolving proxy settings from environment variables.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EnvProxyOutcome<P> {
    /// No non-empty proxy environment variables are set.
    None,
    /// A valid proxy was resolved.
    Proxy(ResolvedProxy<P>),
    /// One or more proxy environment variables are set, but none parsed as a supported proxy URL.
    Invalid {
        /// Highest-precedence non-empty proxy variable that failed validation/parsing.
        source_var: &'static str,
    },
}

impl<P> EnvProxyOutcome<P> {
    /// Returns the parsed proxy if resolution succeeded.
    pub fn into_proxy(self) -> Option<P> {
        match self {
            Self::Proxy(resolved) => Some(resolved.proxy),
            Self::None | Self::Invalid { .. } => None,
        }
    }

    /// Returns a reference to the resolved proxy details if resolution succeeded.
    pub fn as_resolved(&self) -> Option<&ResolvedProxy<P>> {
        match self {
            Self::Proxy(resolved) => Some(resolved),
            Self::None | Self::Invalid { .. } => None,
        }
    }

    /// Returns the environment variable name if a proxy variable was set (valid or invalid).
    pub fn source_var(&self) -> Option<&'static str> {
        match self {
            Self::Proxy(resolved) => Some(resolved.source_var),
            Self::Invalid { source_var } => Some(source_var),
            Self::None => None,
        }
    }
}

/// Normalizes a raw proxy environment variable value into a supported proxy URL.
///
/// Supported schemes: `http`, `https`, `socks`, `socks4`, `socks4a`, `socks5`, `socks5h`
/// (case-insensitive). A bare `socks://` scheme (commonly exported by Nekoray, Clash, V2Ray,
/// and desktop proxy settings) is normalized to `socks5h://` so target DNS resolution runs
/// through the SOCKS5 proxy rather than leaking or failing on blocked local DNS.
///
/// Values without a scheme (e.g. `127.0.0.1:2080`) default to `http://`.
/// Returns `None` for empty strings, unsupported schemes, or obviously malformed values.
pub fn normalize_proxy_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_whitespace) {
        return None;
    }

    if let Some((scheme, rest)) = trimmed.split_once("://") {
        if rest.is_empty() || rest.starts_with('/') {
            return None;
        }
        let normalized_scheme = match scheme.to_ascii_lowercase().as_str() {
            "http" => "http",
            "https" => "https",
            "socks4" => "socks4",
            "socks4a" => "socks4a",
            // Desktop/proxy tools (Nekoray, Clash, KDE/GNOME) export bare `socks://`.
            // Map to `socks5h://` so SOCKS5 handles both the tunnel and hostname resolution.
            "socks" => "socks5h",
            "socks5" => "socks5",
            "socks5h" => "socks5h",
            _ => return None,
        };
        return Some(format!("{normalized_scheme}://{rest}"));
    }

    // Reject unknown `scheme:...` without `//` (except `host:port` / `[::1]:port` / `user:pass@host`).
    if trimmed.starts_with(':') || trimmed.starts_with('/') {
        return None;
    }
    Some(format!("http://{trimmed}"))
}

/// Parses `NO_PROXY` / `no_proxy` bypass entries using `get_env`.
///
/// Whitespace around comma-separated entries is trimmed and empty entries are discarded.
/// Bare IPv6 addresses (such as `::1`) also emit their bracketed URI host form (`[::1]`).
pub fn no_proxy_entries(get_env: impl Fn(&str) -> Option<String>) -> Vec<String> {
    let raw = NO_PROXY_ENV_VARS.iter().find_map(|var| get_env(var));
    let Some(raw) = raw else {
        return Vec::new();
    };
    let mut entries = Vec::new();
    for part in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        entries.push(part.to_string());
        if !part.starts_with('[') && part.parse::<Ipv6Addr>().is_ok() {
            entries.push(format!("[{part}]"));
        }
    }
    entries
}

/// Resolves a proxy from an environment lookup closure and a caller-supplied parser.
///
/// `parse` receives `(normalized_url, no_proxy_entries)` and returns `Some(proxy)` if the
/// HTTP client accepts the URL. Empty variables are skipped; unparseable variables fall
/// through to lower-precedence candidates, and the highest-precedence invalid variable is
/// reported via [`EnvProxyOutcome::Invalid`] if no valid proxy is found.
pub fn resolve_with<P>(
    get_env: impl Fn(&str) -> Option<String>,
    mut parse: impl FnMut(&str, &[String]) -> Option<P>,
) -> EnvProxyOutcome<P> {
    let no_proxy = no_proxy_entries(&get_env);
    let mut first_invalid: Option<&'static str> = None;

    for &var in PROXY_ENV_VARS {
        let Some(raw) = get_env(var) else {
            continue;
        };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(normalized) = normalize_proxy_url(trimmed)
            && let Some(proxy) = parse(&normalized, &no_proxy)
        {
            return EnvProxyOutcome::Proxy(ResolvedProxy {
                source_var: var,
                normalized_url: normalized,
                proxy,
            });
        }
        first_invalid.get_or_insert(var);
    }

    match first_invalid {
        Some(source_var) => EnvProxyOutcome::Invalid { source_var },
        None => EnvProxyOutcome::None,
    }
}

/// Resolves a proxy from the current process environment using `parse`.
pub fn resolve_env_with<P>(parse: impl FnMut(&str, &[String]) -> Option<P>) -> EnvProxyOutcome<P> {
    resolve_with(|key| std::env::var(key).ok(), parse)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    fn env_from<'a>(pairs: &[(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        let map: HashMap<&str, &str> = pairs.iter().copied().collect();
        move |key| map.get(key).map(|v| (*v).to_string())
    }

    #[test]
    fn prefers_https_proxy_over_all_proxy_socks() {
        let get_env = env_from(&[
            ("HTTP_PROXY", "http://127.0.0.1:2080"),
            ("HTTPS_PROXY", "http://127.0.0.1:2080"),
            ("ALL_PROXY", "socks://127.0.0.1:2080"),
            ("NO_PROXY", "localhost, 127.0.0.1, .internal.example"),
        ]);

        let outcome = resolve_with(get_env, |url, no_proxy| {
            Some((url.to_string(), no_proxy.to_vec()))
        });

        assert_eq!(
            outcome,
            EnvProxyOutcome::Proxy(ResolvedProxy {
                source_var: "HTTPS_PROXY",
                normalized_url: "http://127.0.0.1:2080".into(),
                proxy: (
                    "http://127.0.0.1:2080".into(),
                    vec![
                        "localhost".into(),
                        "127.0.0.1".into(),
                        ".internal.example".into(),
                    ],
                ),
            })
        );
    }

    #[test]
    fn prefers_http_proxy_over_all_proxy_when_https_proxy_absent() {
        let get_env = env_from(&[
            ("HTTP_PROXY", "http://127.0.0.1:2080"),
            ("ALL_PROXY", "socks://127.0.0.1:2080"),
        ]);

        let outcome = resolve_with(get_env, |url, _| Some(url.to_string()));
        assert_eq!(
            outcome,
            EnvProxyOutcome::Proxy(ResolvedProxy {
                source_var: "HTTP_PROXY",
                normalized_url: "http://127.0.0.1:2080".into(),
                proxy: "http://127.0.0.1:2080".into(),
            })
        );
    }

    #[test]
    fn normalizes_all_proxy_socks_scheme_to_socks5h() {
        let get_env = env_from(&[("ALL_PROXY", "socks://127.0.0.1:2080")]);
        let outcome = resolve_with(get_env, |url, _| Some(url.to_string()));
        assert_eq!(
            outcome,
            EnvProxyOutcome::Proxy(ResolvedProxy {
                source_var: "ALL_PROXY",
                normalized_url: "socks5h://127.0.0.1:2080".into(),
                proxy: "socks5h://127.0.0.1:2080".into(),
            })
        );
    }

    #[test]
    fn preserves_explicit_socks5_and_socks5h_schemes() {
        assert_eq!(
            normalize_proxy_url("socks5://127.0.0.1:2080").as_deref(),
            Some("socks5://127.0.0.1:2080")
        );
        assert_eq!(
            normalize_proxy_url("SOCKS5H://user:pass@127.0.0.1:2080").as_deref(),
            Some("socks5h://user:pass@127.0.0.1:2080")
        );
        assert_eq!(
            normalize_proxy_url("SOCKS://127.0.0.1:2080").as_deref(),
            Some("socks5h://127.0.0.1:2080")
        );
        assert_eq!(
            normalize_proxy_url("socks4://127.0.0.1:1080").as_deref(),
            Some("socks4://127.0.0.1:1080")
        );
        assert_eq!(
            normalize_proxy_url("socks4a://127.0.0.1:1080").as_deref(),
            Some("socks4a://127.0.0.1:1080")
        );
    }

    #[test]
    fn defaults_schemeless_proxy_to_http_and_rejects_bad_urls() {
        assert_eq!(
            normalize_proxy_url("127.0.0.1:2080").as_deref(),
            Some("http://127.0.0.1:2080")
        );
        assert_eq!(normalize_proxy_url(""), None);
        assert_eq!(normalize_proxy_url("   "), None);
        assert_eq!(normalize_proxy_url("socks://"), None);
        assert_eq!(normalize_proxy_url("ftp://127.0.0.1:2080"), None);
        assert_eq!(normalize_proxy_url("http://bad host:2080"), None);
        assert_eq!(normalize_proxy_url("://127.0.0.1:2080"), None);
    }

    #[test]
    fn skips_empty_and_invalid_higher_precedence_vars() {
        let get_env = env_from(&[
            ("HTTPS_PROXY", "   "),
            ("https_proxy", "ftp://unsupported:2080"),
            ("ALL_PROXY", "socks://127.0.0.1:2080"),
        ]);
        let outcome = resolve_with(get_env, |url, _| Some(url.to_string()));
        assert_eq!(
            outcome,
            EnvProxyOutcome::Proxy(ResolvedProxy {
                source_var: "ALL_PROXY",
                normalized_url: "socks5h://127.0.0.1:2080".into(),
                proxy: "socks5h://127.0.0.1:2080".into(),
            })
        );
    }

    #[test]
    fn reports_invalid_when_only_unsupported_proxy_is_set() {
        let get_env = env_from(&[("ALL_PROXY", "ftp://127.0.0.1:2080")]);
        let outcome = resolve_with(get_env, |url, _| Some(url.to_string()));
        assert_eq!(
            outcome,
            EnvProxyOutcome::Invalid {
                source_var: "ALL_PROXY",
            }
        );
    }

    #[test]
    fn returns_none_when_no_proxy_vars_are_set() {
        let outcome = resolve_with(env_from(&[]), |url, _| Some(url.to_string()));
        assert_eq!(outcome, EnvProxyOutcome::None);
    }

    #[test]
    fn parses_no_proxy_and_brackets_bare_ipv6() {
        let entries = no_proxy_entries(env_from(&[("NO_PROXY", " localhost , , ::1, 127.0.0.1 ")]));
        assert_eq!(entries, vec!["localhost", "::1", "[::1]", "127.0.0.1"]);

        let lowercase = no_proxy_entries(env_from(&[("no_proxy", "*.local,example.com")]));
        assert_eq!(lowercase, vec!["*.local", "example.com"]);

        // Explicit empty NO_PROXY overrides lowercase no_proxy.
        let cleared = no_proxy_entries(env_from(&[("NO_PROXY", ""), ("no_proxy", "*")]));
        assert!(cleared.is_empty());
    }
}
