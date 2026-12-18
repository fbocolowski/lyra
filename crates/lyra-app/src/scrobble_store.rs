//! Secure storage for Last.fm scrobbling credentials.
//!
//! Prefers the OS credential store (Secret Service D-Bus keyring on Linux) via Rune under a
//! dedicated `lyra-lastfm` service name. When the OS keyring is unavailable, falls back to an
//! owner-only `~/.config/lyra/lastfm.json` file (`0700` directory, `0600` file) written
//! atomically via a temporary file + rename.
//!
//! Every function here may block on D-Bus or disk I/O; callers run them on background workers.
//! `api_secret` and `session_key` are redacted in `Debug` and are never written to logs.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use lyra_scrobble::ScrobbleConfig;
use serde::{Deserialize, Serialize};

const SERVICE: &str = "lyra-lastfm";
const ACCOUNT: &str = "lastfm-session";
const FALLBACK_FILE: &str = "lastfm.json";

/// Persisted Last.fm credentials for scrobbling.
///
/// `Debug` redacts `api_secret` and `session_key` (and `api_key`).
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LastFmCredentials {
    pub api_key: String,
    pub api_secret: String,
    pub session_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
}

impl LastFmCredentials {
    /// True when API key, API secret, and session key are all present and non-empty.
    pub fn is_complete(&self) -> bool {
        !self.api_key.trim().is_empty()
            && !self.api_secret.trim().is_empty()
            && !self.session_key.trim().is_empty()
    }

    pub fn config(&self) -> ScrobbleConfig {
        ScrobbleConfig {
            api_key: self.api_key.clone(),
            api_secret: self.api_secret.clone(),
        }
    }
}

impl std::fmt::Debug for LastFmCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LastFmCredentials")
            .field("api_key", &redact(&self.api_key))
            .field("api_secret", &"<redacted>")
            .field("session_key", &"<redacted>")
            .field("username", &self.username)
            .finish()
    }
}

fn redact(value: &str) -> &'static str {
    if value.is_empty() {
        "<empty>"
    } else {
        "<redacted>"
    }
}

trait Vault {
    fn write(&self, bytes: &[u8]) -> Result<(), String>;
    fn read(&self) -> Result<Option<Vec<u8>>, String>;
    fn delete(&self) -> Result<(), String>;
}

struct SystemVault;

impl Vault for SystemVault {
    fn write(&self, bytes: &[u8]) -> Result<(), String> {
        rune::credentials::Credentials::system()
            .write(SERVICE, ACCOUNT, bytes)
            .map_err(|e| e.to_string())
    }

    fn read(&self) -> Result<Option<Vec<u8>>, String> {
        match rune::credentials::Credentials::system().read(SERVICE) {
            Ok(Some(stored)) => Ok(Some(stored.secret().to_vec())),
            Ok(None) => Ok(None),
            Err(e) => Err(e.to_string()),
        }
    }

    fn delete(&self) -> Result<(), String> {
        rune::credentials::Credentials::system()
            .delete(SERVICE)
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
}

#[derive(Serialize, Deserialize)]
struct StoredCredentials {
    #[serde(flatten)]
    creds: LastFmCredentials,
    #[serde(default)]
    generation: u64,
    #[serde(default)]
    forgotten: bool,
}

fn encode(creds: &LastFmCredentials, generation: u64, forgotten: bool) -> Result<Vec<u8>, String> {
    serde_json::to_vec(&StoredCredentials {
        creds: creds.clone(),
        generation,
        forgotten,
    })
    .map_err(|e| format!("couldn't encode Last.fm credentials: {e}"))
}

fn decode(bytes: &[u8]) -> Option<StoredCredentials> {
    serde_json::from_slice(bytes).ok()
}

fn unix_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn next_generation(existing: u64) -> u64 {
    let now = unix_millis();
    if now > existing {
        now
    } else {
        existing.saturating_add(1)
    }
}

fn read_stored(vault: &impl Vault) -> Option<StoredCredentials> {
    vault.read().ok().flatten().and_then(|bytes| decode(&bytes))
}

fn current_generation(vault: &impl Vault, config: Option<&Path>) -> u64 {
    let from_vault = read_stored(vault).map(|s| s.generation).unwrap_or(0);
    let from_file = config
        .and_then(read_fallback)
        .map(|s| s.generation)
        .unwrap_or(0);
    from_vault.max(from_file)
}

/// Loads saved Last.fm credentials from the OS keyring or private fallback file.
pub fn load() -> Option<LastFmCredentials> {
    load_in(&SystemVault, fallback_dir().as_deref(), rune::is_headless())
}

fn load_in(vault: &impl Vault, config: Option<&Path>, headless: bool) -> Option<LastFmCredentials> {
    if headless {
        return None;
    }
    let from_vault = read_stored(vault);
    let from_file = config.and_then(read_fallback);
    let winner = match (from_vault, from_file) {
        (Some(vault_session), Some(file_session)) => {
            if file_session.generation > vault_session.generation {
                file_session
            } else {
                vault_session
            }
        }
        (Some(session), None) | (None, Some(session)) => session,
        (None, None) => return None,
    };
    if winner.forgotten || !winner.creds.is_complete() {
        None
    } else {
        Some(winner.creds)
    }
}

/// Saves Last.fm credentials to the OS keyring, falling back to `~/.config/lyra/lastfm.json`.
pub fn save(creds: &LastFmCredentials) -> Result<(), String> {
    save_in(
        &SystemVault,
        fallback_dir().as_deref(),
        rune::is_headless(),
        creds,
    )
}

fn save_in(
    vault: &impl Vault,
    config: Option<&Path>,
    headless: bool,
    creds: &LastFmCredentials,
) -> Result<(), String> {
    if !creds.is_complete() {
        return Err("Last.fm credentials are incomplete".into());
    }
    if headless {
        return Ok(());
    }
    let generation = next_generation(current_generation(vault, config));
    let json = encode(creds, generation, false)?;
    match vault.write(&json) {
        Ok(()) => {
            remove_fallback(config);
            Ok(())
        }
        Err(e) => {
            log::warn!(
                "OS credential store unavailable for Last.fm ({e}); falling back to config file"
            );
            write_fallback(config, &json)
        }
    }
}

/// Removes saved Last.fm credentials from the OS keyring and fallback file.
pub fn clear() {
    clear_in(&SystemVault, fallback_dir().as_deref(), rune::is_headless());
}

fn clear_in(vault: &impl Vault, config: Option<&Path>, headless: bool) {
    if headless {
        return;
    }
    let generation = next_generation(current_generation(vault, config));
    match vault.delete() {
        Ok(()) => remove_fallback(config),
        Err(e) => {
            log::warn!(
                "OS credential store unavailable for Last.fm ({e}); recording disconnect locally"
            );
            if let Ok(json) = encode(&LastFmCredentials::default(), generation, true)
                && let Err(write_err) = write_fallback(config, &json)
            {
                log::warn!("{write_err}");
            }
        }
    }
}

fn fallback_dir() -> Option<PathBuf> {
    dirs::config_dir().map(|d| d.join("lyra"))
}

fn fallback_path(dir: &Path) -> PathBuf {
    dir.join(FALLBACK_FILE)
}

fn unique_tmp_path(dir: &Path) -> PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    dir.join(format!(".{FALLBACK_FILE}.{}.{seq}.tmp", std::process::id()))
}

fn read_fallback(dir: &Path) -> Option<StoredCredentials> {
    let bytes = std::fs::read(fallback_path(dir)).ok()?;
    decode(&bytes)
}

fn write_fallback(dir: Option<&Path>, json: &[u8]) -> Result<(), String> {
    let Some(dir) = dir else {
        return Err("couldn't determine config directory for Last.fm credentials".into());
    };
    std::fs::create_dir_all(dir)
        .map_err(|e| format!("couldn't create Last.fm config directory: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("couldn't secure Last.fm config directory: {e}"))?;
    }
    let path = fallback_path(dir);
    let tmp = unique_tmp_path(dir);
    let write_res = (|| -> std::io::Result<()> {
        use std::io::Write;
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts.open(&tmp)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
        file.write_all(json)?;
        file.sync_all()?;
        std::fs::rename(&tmp, &path)?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("couldn't save Last.fm credentials: {e}"));
    }
    Ok(())
}

fn remove_fallback(dir: Option<&Path>) {
    if let Some(dir) = dir {
        let _ = std::fs::remove_file(fallback_path(dir));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_creds(session: &str) -> LastFmCredentials {
        LastFmCredentials {
            api_key: "key-12345".into(),
            api_secret: "super-secret-lastfm-value".into(),
            session_key: session.into(),
            username: Some("rj".into()),
        }
    }

    struct MemVault {
        inner: std::sync::Mutex<MemState>,
    }

    #[derive(Default)]
    struct MemState {
        secret: Option<Vec<u8>>,
        fail_write: bool,
        fail_read: bool,
        fail_delete: bool,
    }

    impl MemVault {
        fn ok(secret: Option<Vec<u8>>) -> Self {
            Self {
                inner: std::sync::Mutex::new(MemState {
                    secret,
                    ..Default::default()
                }),
            }
        }

        fn unavailable() -> Self {
            Self {
                inner: std::sync::Mutex::new(MemState {
                    secret: None,
                    fail_write: true,
                    fail_read: true,
                    fail_delete: true,
                }),
            }
        }
    }

    impl Vault for MemVault {
        fn write(&self, bytes: &[u8]) -> Result<(), String> {
            let mut state = self.inner.lock().expect("vault");
            if state.fail_write {
                return Err("secret service unavailable".into());
            }
            state.secret = Some(bytes.to_vec());
            Ok(())
        }

        fn read(&self) -> Result<Option<Vec<u8>>, String> {
            let state = self.inner.lock().expect("vault");
            if state.fail_read {
                return Err("secret service unavailable".into());
            }
            Ok(state.secret.clone())
        }

        fn delete(&self) -> Result<(), String> {
            let mut state = self.inner.lock().expect("vault");
            if state.fail_delete {
                return Err("secret service unavailable".into());
            }
            state.secret = None;
            Ok(())
        }
    }

    #[test]
    fn debug_redacts_secret_and_session_key() {
        let creds = sample_creds("sk-top-secret-999");
        let shown = format!("{creds:?}");
        assert!(!shown.contains("super-secret-lastfm-value"), "{shown}");
        assert!(!shown.contains("sk-top-secret-999"), "{shown}");
        assert!(!shown.contains("key-12345"), "{shown}");
        assert!(shown.contains("<redacted>"), "{shown}");
        assert!(shown.contains("rj"), "{shown}");
    }

    #[test]
    fn keyring_save_load_clear_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let vault = MemVault::ok(None);
        let creds = sample_creds("sk-keyring");

        save_in(&vault, Some(dir.path()), false, &creds).unwrap();
        assert!(!fallback_path(dir.path()).exists());
        assert_eq!(load_in(&vault, Some(dir.path()), false), Some(creds));

        clear_in(&vault, Some(dir.path()), false);
        assert!(load_in(&vault, Some(dir.path()), false).is_none());
    }

    #[test]
    fn fallback_file_round_trips_with_strict_permissions() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("lyra");
        let vault = MemVault::unavailable();
        let creds = sample_creds("sk-fallback");

        save_in(&vault, Some(&dir), false, &creds).unwrap();
        assert_eq!(load_in(&vault, Some(&dir), false), Some(creds));

        // Ensure atomic write left no temporary files behind.
        let entries: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, vec![FALLBACK_FILE.to_string()]);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let dir_mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
            assert_eq!(dir_mode, 0o700, "config directory must be 0700");
            let file_mode = std::fs::metadata(fallback_path(&dir))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(file_mode, 0o600, "lastfm.json must be 0600");
        }

        // Headless runs never load or touch stored credentials.
        assert!(load_in(&vault, Some(&dir), true).is_none());

        clear_in(&vault, Some(&dir), false);
        assert!(load_in(&vault, Some(&dir), false).is_none());
    }

    #[test]
    fn newer_fallback_beats_stale_keyring_and_clear_tombstones() {
        let dir = tempfile::tempdir().unwrap();
        let old = encode(&sample_creds("sk-old"), 1, false).unwrap();
        let vault = MemVault {
            inner: std::sync::Mutex::new(MemState {
                secret: Some(old),
                fail_write: true,
                fail_read: false,
                fail_delete: true,
            }),
        };

        let fresh = sample_creds("sk-fresh");
        save_in(&vault, Some(dir.path()), false, &fresh).unwrap();
        assert_eq!(load_in(&vault, Some(dir.path()), false), Some(fresh));

        clear_in(&vault, Some(dir.path()), false);
        assert!(
            load_in(&vault, Some(dir.path()), false).is_none(),
            "failed keyring delete must not resurrect disconnected Last.fm credentials"
        );
    }

    #[test]
    fn keyring_save_removes_fallback_and_rejects_incomplete_credentials() {
        let dir = tempfile::tempdir().unwrap();
        let vault_down = MemVault::unavailable();
        save_in(&vault_down, Some(dir.path()), false, &sample_creds("sk-1")).unwrap();
        assert!(fallback_path(dir.path()).exists());

        let vault_up = MemVault::ok(None);
        let updated = sample_creds("sk-2");
        save_in(&vault_up, Some(dir.path()), false, &updated).unwrap();
        assert!(!fallback_path(dir.path()).exists());
        assert_eq!(load_in(&vault_up, Some(dir.path()), false), Some(updated));

        let incomplete = LastFmCredentials {
            api_key: "key".into(),
            api_secret: "".into(),
            session_key: "sk".into(),
            username: None,
        };
        assert!(save_in(&vault_up, Some(dir.path()), false, &incomplete).is_err());
    }
}
