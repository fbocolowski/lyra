# Lyra Security Audit & Hardening Report

**Scope:** Full workspace security review and hardening pass (`v0.5.0`, all 9 Rust workspace crates, C FFI shims, packaging/install/fetch shell scripts, and desktop/IPC integrations).

---

## 1. Executive Summary

Lyra is a native Linux desktop client for Apple Music written in Rust (`edition = 2024`, MSRV `1.99`). Its architecture cleanly isolates unsafe FFI into a single dedicated crate (`lyra-fairplay`), while all other library crates enforce `#![forbid(unsafe_code)]` and the desktop binary crate (`lyra-app`) contains zero `unsafe` code:

| Crate | `unsafe` Posture | Security-Relevant Surfaces |
| --- | --- | --- |
| `lyra-core` | `#![forbid(unsafe_code)]` | `Credentials` / `DrmAccount` types (redacted `Debug`) |
| `lyra-audio` | `#![forbid(unsafe_code)]` (test-only `GlobalAlloc` in `tests/hot_paths.rs`) | PipeWire output, ALAC/AAC/EC-3 decode, EQ, HRTF |
| `lyra-stream` | `#![forbid(unsafe_code)]` | HTTPS-only HLS/fMP4/CBCS streaming, encrypted media cache, pinned downloads |
| `lyra-player` | `#![forbid(unsafe_code)]` | Playback orchestration, FairPlay decryptor wiring |
| `lyra-apple` | `#![forbid(unsafe_code)]` | `amp-api` HTTPS client, developer JWT scraping/cache, listening history spool |
| `lyra-mpris` | `#![forbid(unsafe_code)]` | Session D-Bus `org.mpris.MediaPlayer2.lyra` interface |
| `lyra-scrobble` | `#![forbid(unsafe_code)]` | Last.fm API 2.0 client & offline scrobble queue |
| `lyra-app` | Zero `unsafe` blocks | Credential fallback store, prefs, Discord IPC, self-updater, external URL opener, FairPlay setup, notifications, tray, keep-awake |
| `lyra-fairplay` | `#![warn(clippy::undocumented_unsafe_blocks)]` + C (`guard.c`) | `libhybris` Android `.so` loader, C++ ABI bridge, Apple ID/2FA sign-in, `getaddrinfo` hook, session storage |

This audit identified and remediated **12 concrete security findings** across archive extraction, download redirect validation, Discord IPC peer verification, shell installer/fetcher scripts, filesystem permissions, DNS response validation, C/FFI defensive bounds & null checks, and credential memory hygiene, while documenting **4 architectural trust boundaries** and **4 verified-safe subsystems**.

---

## 2. Threat Model & Trust Boundaries

### 2.1 Assets to Protect
1. **Apple ID credentials & 2FA codes** (transient in memory during interactive sign-in; never persisted by Lyra).
2. **Apple Music session tokens** (`Media-User-Token` / `MUSIC_TOKEN`, developer JWT, FairPlay device identity `adi.pb`, `IC-Info.sids`, `fsi.pdat`, `mpl_db/`).
3. **User execution integrity** (self-updater, `install.sh`, `scripts/fetch-fairplay-libs.sh`, `open_url` browser launch).
4. **Local user privacy** (listening history spool, offline scrobble queue, recent searches, Discord Rich Presence exposure).

### 2.2 Trust Boundaries & Adversary Model
- **Local unprivileged co-tenant on multi-user Linux hosts:** Can observe world-readable files/directories, plant symlinks or rogue Unix domain sockets in world-writable `/tmp`, or inspect predictable temp file paths.
- **Network / MITM / Compromised CDN / Redirector:** Can attempt TLS downgrade, malicious HTTP redirects during updates or API pagination, spoofed UDP DNS packets to the fallback resolver, or maliciously crafted release tarballs / API JSON payloads.
- **Upstream API / Metadata Injection:** Untrusted track/release strings (titles, URLs, version tags, archive paths) crossing into filesystem paths, shell commands, URL openers, D-Bus properties, or Discord IPC payloads.
- **In-Process Android Binary Boundary (`libhybris`):** Apple's closed-source Android x86_64 `.so` libraries execute inside the Lyra process address space. Supply-chain integrity is enforced via commit-pinned HTTPS sources and mandatory SHA-256 verification (`android/fairplay-libs.lock`) before loading; runtime crashes/C++ exceptions are contained per-thread by `guard.c`.

---

## 3. Security Findings & Remediation Matrix

| ID | Severity | Component / File | Finding Summary | Status |
| --- | --- | --- | --- | --- |
| **SEC-001** | **High** | `crates/lyra-app/src/update.rs` | Self-updater shelled out to `tar -xzf` without validating entries against path traversal (`..`), absolute paths, symlinks/hardlinks, special device nodes, setuid/world-writable modes, or gzip decompression bombs. | **Fixed** — Replaced subprocess `tar` with a pure-Rust `flate2` + `BoundedReader` tar extractor enforcing strict entry-type allowlist (`0`/`\0`/`5` only), path normalization & traversal/NUL rejection, `create_new(true)` overwrite prevention, symlink-free path checks, mode sanitization, total/entry byte & entry-count caps, gzip trailer validation, and non-symlink check on `lyra/install.sh`. |
| **SEC-002** | **High** | `crates/lyra-app/src/update.rs` | Self-updater shared `setup::agent()` which followed HTTP redirects to any HTTPS host, and `parse_release` / `apply` did not strictly reject path-traversal characters in `tag_name` / `version` or narrow `html_url` to Lyra's release prefix. | **Fixed** — Dedicated `updater_agent()` with `.https_only(true).max_redirects(0)` manually validates every redirect hop against an explicit GitHub release host allowlist (`github.com`, `objects.githubusercontent.com`, `release-assets.githubusercontent.com`, `github-releases.githubusercontent.com`) and port 443; `is_valid_version_tag` rejects invalid tags and `..`. |
| **SEC-003** | **High** | `crates/lyra-app/src/discord.rs` | `connect()` called `UnixStream::connect()` directly on `/tmp/discord-ipc-*` without checking for symlinks, file type, socket owner UID, or connected peer UID (`SO_PEERCRED`), allowing local socket-squatting/symlink redirection attacks on shared `/tmp`. | **Fixed** — `connect_verified()` checks `symlink_metadata()` (`is_socket()` and `uid() == geteuid()` without following symlinks) prior to connect, then verifies peer UID via `SO_PEERCRED` (`rustix::net::sockopt::socket_peercred`) before sending any handshake frame; continues scanning remaining slots on mismatch. `XDG_RUNTIME_DIR` is searched prior to `/tmp`. |
| **SEC-004** | **High** | `install.sh` | `$VERSION` (from `--version` or GitHub API JSON) was not validated, `SHA256SUMS` lookup used substring `grep -F` (vulnerable to filename prefix/comment spoofing), and `tar -xzf` extracted without checking for path traversal or special file types. | **Fixed** — Enforced strict `^v?[0-9]+\.[0-9]+\.[0-9]+([.-][0-9A-Za-z._-]+)?$` + no-`..` validation on `$VERSION`; replaced `grep -F` with exact 2-column 64-hex `awk` match + `sha256sum -c --strict`; added pre-extraction tar path and entry-type verification plus `[ -f ... ] && [ ! -L ... ]` check on `lyra/install.sh`. |
| **SEC-005** | **High** | `crates/lyra-fairplay/src/android/dns.rs` | `public_lookup()` ignored the UDP sender address returned by `recv_from()`, used a predictable `nanos ^ pid` 16-bit DNS TXID, and `dns_answers()` omitted QR=1, RCODE=0, IN class, reserved label-bit (`0x40`/`0x80`), step-bound, and checked-arithmetic checks. | **Fixed** — Generates TXID from `/dev/urandom`, verifies every UDP reply originates from `1.1.1.1:53` or `8.8.8.8:53` (bounding ignored bogus packets), validates QR/RCODE/class/label tags with checked arithmetic, validates `sa_family` length in `socket_addr()`, checks allocation size overflow in `build()`, and checks `getsockopt` return code + `EINTR` in `probe()`. |
| **SEC-006** | **Medium** | `crates/lyra-app/src/share.rs`, `crates/lyra-app/src/ui/settings.rs` | External URL launches (`tx.open_url(&page)`) lacked a centralized scheme/character allowlist, risking `file://`, `javascript:`, `http://`, control-character, userinfo-spoofing, or leading-`-` option injection if an untrusted URL ever reached `open_url`. | **Fixed** — Added `share::validate_external_url` and `share::safe_open_url` enforcing lowercase `https://`, non-empty valid host, no userinfo (`@`), no backslashes, no control/whitespace chars, no leading `-`, max 2048 bytes; wired `ui/settings.rs` through `safe_open_url`. |
| **SEC-007** | **Medium** | `crates/lyra-app/src/{account.rs,app/prefs.rs,setup.rs}`, `crates/lyra-apple/src/{activity/delivery.rs,token.rs}`, `crates/lyra-scrobble/src/queue.rs`, `crates/lyra-fairplay/src/{session.rs,signout.rs}` | Config, spool, scrobble queue, token cache, and FairPlay session directories/files did not consistently create `0700` dirs / `0600` files atomically via unique `O_EXCL` temp files or tighten pre-existing looser modes (`0755`/`0644`); `signout::mark_pending` used plain `create_dir_all`. | **Fixed** — Enforced `0700` directory creation & tightening, `0600` creation-time permissions via `OpenOptionsExt::mode(0o600)` + `create_new(true)` (or `NamedTempFile` + explicit `0o600`), `sync_all()`, atomic rename, temp cleanup on failure, and permission tightening on load for existing looser files across all listed modules. |
| **SEC-008** | **Medium** | `scripts/fetch-fairplay-libs.sh`, `scripts/package-lyra.sh` | `fetch-fairplay-libs.sh` wrote to predictable temp paths (`$dest/.$name.download`, `$dest/.stub.c`, `$dest/.stub.map`) without `mktemp -d` / `trap` cleanup, omitted `--option` argument count checks, and did not validate lockfile `https://` source URLs or basename-only `.so` names; `package-lyra.sh` used predictable `${dest}.part.$$` and `echo` into `sha256sum`. | **Fixed** — `fetch-fairplay-libs.sh` now creates a private `0700` `mktemp -d` staging directory inside `$dest` with `trap 'rm -rf -- ...' EXIT INT TERM`, validates lockfile sources (`^https://...`) and filenames (`^[A-Za-z0-9._+-]+\.so$`, no `..`), checks option args, and verifies non-empty 64-hex hashes; `package-lyra.sh` uses `mktemp` and `printf`. |
| **SEC-009** | **Medium** | `crates/lyra-fairplay/src/android/loader.rs` | Bionic FORTIFY hook `__memchr_chk` ignored destination buffer bound `_size` and did not guard against null pointers, weakening bounds enforcement for loaded Android libraries. | **Fixed** — Enforces `if n > size { libc::abort(); }` matching Bionic `__fortify_fatal` (caught cleanly inside `guarded()`), and returns NULL safely when `s.is_null() || n == 0`. |
| **SEC-010** | **Medium** | `crates/lyra-fairplay/src/android/{guard.c,abi.rs,client.rs}` | `guard.c` lacked `volatile` on thread-local `innermost` and a null check on `body`; `client.rs` callbacks (`on_credentials`, `on_dialog`) and `purchase_playlist` dereferenced `SharedPtr` / `PRESENTATION` pointers without null checks; `abi.rs` `StdVector::items` lacked alignment/ZST guards and `StdString::owned`/`emplace` lacked overflow/bounds checks. | **Fixed** — Hardened `guard.c` (`sigjmp_buf *volatile innermost`, `if (!body) return 1;`), added defensive null checks across `client.rs`, and added alignment/ZST/overflow/bounds checks in `abi.rs`. |
| **SEC-011** | **Low** | `crates/lyra-fairplay/src/android/client.rs`, `crates/lyra-app/src/app/account.rs` | `on_credentials` logged Apple's prompt title/message at `INFO` level (which can contain PII such as user email/phone); `Account::user` was not zeroed on drop; interior-NUL error path in `CString::new(password)` dropped unzeroed bytes; `app/account.rs` dropped temporary `pw: String` without zeroing. | **Fixed** — Removed Apple prompt text from `INFO` logs (and dropped 2 unused C++ symbols from `apple.rs`), zeroed `Account::user` and `CString::new` error buffers via `signin::zero`, and zeroed temporary password bytes in `app/account.rs` safely via `fill(0)` + `std::hint::black_box`. |
| **SEC-012** | **Low** | `install.sh`, `scripts/install-lyra.sh` | Option-terminator `--` was omitted on several `rm`, `curl`, and `bash` invocations using path/URL variables. | **Fixed** — Added `--` terminators and safe quoting across `install.sh`, `scripts/fetch-fairplay-libs.sh`, `scripts/install-lyra.sh`, and `scripts/package-lyra.sh`. |
| **SEC-013** | **Low** | `crates/lyra-scrobble/src/client.rs` | `ureq::Agent` does not explicitly set `.https_only(true)` / `.max_redirects(0)` (default base URL is hardcoded `https://ws.audioscrobbler.com/2.0/`, while unit tests connect to `http://127.0.0.1`). | **Recommended Follow-up** — Outside Wave 1D edit scope (Wave 1C owns `lyra-scrobble` integration); recommend setting `.https_only(api_base.starts_with("https://")).max_redirects(0)`. |
| **SEC-014** | **Info** | `crates/lyra-fairplay/` + `android/libhybris-core.so` | Closed-source Android FairPlay `.so` libraries execute in-process via `libhybris`. | **Accepted Risk / Architectural Boundary** — Mitigated by commit-pinned HTTPS sources and mandatory SHA-256 verification (`android/fairplay-libs.lock`), `guard.c` `SIGABRT` isolation, and `0700` session storage. Future out-of-process sandbox helper could further isolate this boundary. |
| **SEC-015** | **Info** | `crates/lyra-fairplay/src/android/dns.rs` | Fallback public DNS queries (`1.1.1.1`, `8.8.8.8`) use plain UDP/53 when the system resolver returns unreachable Apple CDN edges. | **Accepted Risk / Mitigated** — Only IPv4 connectivity verdicts are affected; subsequent HTTPS requests remain protected by TLS certificate verification in Apple's `libcurl.so`. Source IP/port, CSPRNG TXID, and strict packet parsing hardened in SEC-005. |
| **SEC-016** | **Info** | `crates/lyra-fairplay/src/android/{client.rs,loader.rs}` | Several C++ wrapper objects (`HTTPMessage`, `URLRequest`, `PurchaseRequest`, `emplace` control blocks, request body buffer) are intentionally leaked, and `loader.rs` calls `std::env::set_var` once during initialization. | **Accepted Risk / Architectural Boundary** — Intentional to avoid use-after-free against opaque Android C++ destructors and background callbacks; `set_environment` runs once under `STARTING` before Android libraries spawn threads. |
| **SEC-017** | **Info** | `crates/lyra-app/src/app/prefs.rs` | Audited `Saved` schema in `~/.config/lyra/prefs.json`. | **Verified / Hardened** — Contains no credentials, tokens, or secrets (only UI/playback preferences, recent searches, and playlist ordering). Parent `~/.config/lyra` directory is now enforced `0700` before every save. |
| **SEC-018** | **Info** | `lyra-core`, `lyra-apple`, `lyra-fairplay`, `lyra-scrobble`, `lyra-player`, `lyra-app` | Audited credential redaction across all `Debug` impls, error types, and log statements. | **Verified** — `Credentials`, `DrmAccount`, `Secret`, `ScrobbleConfig`, `Scrobbler` redact secrets; `lyra-apple::redact_secrets` scrubs JWTs/headers/cookies/JSON fields from `ureq` errors; `lyra-stream` replaces `ureq::Error` text with generic messages; zero credential leaks found. |
| **SEC-019** | **Info** | `crates/lyra-stream/src/{cache.rs,downloads.rs}` | Audited local media cache and offline downloads store. | **Verified** — Strips signed query parameters (`hdnea`, `token`, `signature`, `x-amz-*`, etc.) and userinfo before hashing or persisting; verifies SHA-256 checksums on read; stores only encrypted CBCS fMP4 bytes (never decrypted audio or FairPlay keys). |
| **SEC-020** | **Info** | `crates/lyra-mpris/src/linux.rs` | Audited MPRIS2 D-Bus service surface. | **Verified** — Bound to user session bus only (`org.mpris.MediaPlayer2.lyra`); `OpenUri` is a no-op; `SetVolume` rejects non-finite floats and clamps to `[0.0, 1.0]`; `SetPosition` validates track object path and duration bounds; exposes only public playback metadata. |

---

## 4. `unsafe` & C FFI Surface Inventory

All production `unsafe` code in the workspace is strictly confined to `crates/lyra-fairplay/` (compiled with `#![warn(clippy::undocumented_unsafe_blocks)]`) and two small C files (`guard.c`, `stub.c`). One test-only `unsafe impl GlobalAlloc` exists in `crates/lyra-audio/tests/hot_paths.rs` for allocation counting during tests.

### 4.1 Rust `unsafe` Inventory (`crates/lyra-fairplay/src/`)

| File | `unsafe { }` Blocks | `unsafe fn` | `unsafe impl` | Primary Safety Invariants |
| --- | :---: | :---: | :---: | --- |
| `src/lib.rs` | 16 | 3 | 1 | Calls `ffi::Api` entry points serialized under `STARTED` / `FfiLock` on 8 MiB FFI stacks; validates pointers/sizes in `auth_callback` (zeroing replies) and `lossy`; calls `_exit` after flushing stdio. `KeyContext: Send` is safe because handles are only passed back under `FfiLock`. |
| `src/signin.rs` | 1 | 0 | 0 | `std::ptr::write_volatile` over exclusive `&mut [u8]` slice followed by `SeqCst` compiler fence to zero secrets on drop. |
| `src/android/mod.rs` | 9 | 11 | 0 | `extern "C"` boundary shims implementing `ffi::Api`; every entry point wraps logic in `catch_unwind` (`boundary()`) so Rust panics never unwind across C frames; checks non-null pointers before dereferencing. |
| `src/android/loader.rs` | 15 | 4 | 2 | Loads `libhybris-core.so` and Apple's Android `.so`s once under `STARTING`; installs `hook` callback; `__memchr_chk` enforces Bionic `n <= size` bound and null guard; `Android: Send + Sync` holds immutable process-wide handles. |
| `src/android/apple.rs` | 1 | 0 | 2 | Transmutes resolved mangled C++ symbol pointers from `android_dlsym` to typed `unsafe extern "C" fn` signatures matching SysV LP64 ABI; `Apple: Send + Sync` holds immutable function/vtable pointers. |
| `src/android/abi.rs` | 16 | 10 | 1 | Manual x86_64 NDK `libc++` layouts (`SharedPtr`, `StdVector`, `StdString`, `StdFunction`, `CallableVTable`) verified by layout unit tests; `StdVector::items` checks non-null/alignment/ZST; `StdString::owned` uses `checked_add`; `emplace` asserts non-null vtable and in-bounds offset. |
| `src/android/client.rs` | 45 | 6 | 2 | Drives Apple's `storeservicescore` / `FootHill` / `SVPlaybackLeaseManager` under `calls` mutex and `guarded()` abort guard; all callbacks check non-null `SharedPtr`, object, and `PRESENTATION` pointers; zeroes credentials on drop and error paths. |
| `src/android/dns.rs` | 37 | 6 | 0 | Translates Bionic `struct addrinfo` <-> glibc `getaddrinfo`/`freeaddrinfo` (layout verified by unit tests); validates `sa_family` length, checked allocation sizes in `build`, `poll`/`getsockopt`/`close` lifecycle on owned non-blocking fds. |
| `src/lock_tests.rs` | 4 | 0 | 0 | Test-only mock `ffi::Api` callbacks exercising `FfiLock` and `auth_callback` concurrency. |

### 4.2 C Source Inventory

| File | Lines | Audit Summary |
| --- | :---: | --- |
| `crates/lyra-fairplay/src/android/guard.c` | 64 | Installs a process-wide `SIGABRT` handler once via `pthread_once` (`SA_NODEFER`) that `siglongjmp`s to the calling thread's `innermost` `sigjmp_buf` when inside `lyra_guarded_call`, or restores the previous disposition and re-raises `SIGABRT` outside a guard. Hardened with `volatile` on `innermost` and `outer`, plus a null check on `body`. Formatted per `.clang-format`. |
| `android/stubs/stub.c` | 6 | Single dummy symbol (`char lyra_android_stub;`) linked into empty `libandroid.so`, `libOpenSLES.so`, and `libdl.so` (with `libdl.map` version script). Zero logic, zero attack surface. |

---

## 5. Verification Summary

### 5.1 Security Unit Tests Added
- **Filesystem & Secret Permissions:**
  - `lyra-app`: `account::tests::fallback_enforces_0700_dir_and_0600_file_and_tightens_looser_modes`
  - `lyra-apple`: `activity::delivery::tests::spool_dir_and_file_enforce_private_permissions`, `token::tests::token_cache_uses_private_dir_and_file_modes`
  - `lyra-scrobble`: `queue::tests::save_and_load_enforce_0700_dir_and_0600_file_permissions`
  - `lyra-fairplay`: `session::tests::session_dir_and_files_enforce_0700_and_0600_modes`
- **Discord IPC Verification:**
  - `lyra-app`: `discord::tests::connect_verified_rejects_non_socket_symlink_and_uid_mismatch`, `discord::tests::socket_dirs_prefers_xdg_runtime_dir_before_tmp`
- **Self-Updater Extraction & Host Allowlist:**
  - `lyra-app`: `update::tests::extracts_safe_tar_gz_and_sanitizes_permissions`, `update::tests::rejects_path_traversal_absolute_paths_and_nul_bytes`, `update::tests::rejects_symlinks_hardlinks_devices_and_fifos`, `update::tests::rejects_decompression_bombs_excessive_entries_and_duplicates`, `update::tests::validates_download_hosts_and_release_tags`
- **External URL Allowlist:**
  - `lyra-app`: `share::tests::external_url_validator_allows_only_clean_https_urls`
- **FFI & DNS Hardening:**
  - `lyra-fairplay`: `android::loader::tests::memchr_chk_respects_null_zero_bounds_and_fortify`, `android::dns::tests::rejects_spoofed_or_malformed_dns_packets_and_short_sockaddrs`

### 5.2 Automated Checks Executed
- `scripts/lint.sh` (C `clang-format --dry-run --Werror`, `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and `sh -n` / `bash -n` syntax checks across `install.sh`, `scripts/*.sh`, `android/*.sh`).
- `cargo test --locked --workspace` (all unit & integration tests across all 9 crates).
- `install.sh --version` validation smoke tests verifying rejection of traversal/injection tags and acceptance of valid SemVer tags.
- `scripts/fetch-fairplay-libs.sh` validation smoke tests (`--dest`/`--lock`/`--stubs` missing-arg rejection, `mktemp -d` cleanup).
