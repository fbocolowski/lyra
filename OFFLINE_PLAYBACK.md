# Offline Playback in Lyra

This document records the verified technical behavior and DRM boundaries of Lyra's offline download and playback pipeline across `lyra-fairplay`, `lyra-stream`, `lyra-player`, and `lyra-app`.

## What Works with 100% Zero Network

1. **Uploaded / Unencrypted Library Songs (`i.*`)**
   - Personal library uploads in iCloud Music Library are served by Apple's `webPlayback` endpoint as plain unencrypted audio files (AAC, ALAC, or MP3) without FairPlay CBCS encryption.
   - Pinning an uploaded song saves the verified audio file (`songs/<sha256>/media.audio`) and metadata (`song.json`, with `requires_drm: false` and a SHA-256 checksum) into the download store (`~/.local/share/lyra/downloads`).
   - On playback, `NativePlayback` resolves the pinned track directly from disk before touching catalog credentials or HTTP, and opens it via `lyra_audio::Decoder::open_at` with **zero network calls, zero catalog tokens, and no FairPlay session requirement**.
   - These tracks always report **`Available offline`** in the Downloaded view.

2. **Downloaded Library & Local Artwork Browsing**
   - The Downloaded view reads `collections.json` and `leases.json` (`0700` directory / `0600` file permissions) straight from disk without contacting Apple's catalog API.
   - Downloaded cover art (`artwork/<sha256>`) is loaded from `lyra_stream::downloads::Store::artwork` before any HTTP fetch. When **Offline Mode** is enabled, remote image fetches are skipped completely.
   - Playing collections or individual tracks from Downloaded works even when signed out of Apple's catalog web API or fully disconnected.

3. **Offline Mode**
   - Toggling **Offline Mode** on the Downloaded page persists `offline_mode` in `~/.config/lyra/prefs.json` and notifies `NativePlayback` and `lyra_fairplay::Account`.
   - When enabled:
     - `Resolver::resolve_cached` serves only pinned downloads from disk and fails fast for unpinned tracks without touching the network.
     - Prefetching resolves pinned upcoming tracks locally (preserving gapless, crossfade, and AutoMix transitions between downloaded uploads/tracks) without making catalog requests.
     - Background catalog enrichment, lyrics fetches, listening-history/Last.fm now-playing calls, autoplay recommendation fetches, and startup token/catalog refreshes are skipped.
     - `lyra-fairplay` starts with `DrmConfig.offline_only = 1`, skips network lease/token renewal at startup, preserves `mpl_db/kvs.sqlitedb`, and fails fast on missing keys instead of running multi-second network retry loops.

4. **FairPlay-Protected Catalog Downloads While a Cached Lease Is Active**
   - Pinned Apple Music catalog tracks store the encrypted fMP4 container (`media.mp4`) and sanitized HLS receipt (`song.json`) with SHA-256 integrity verification on write and read. Lyra never stores decrypted samples or forged key material.
   - When downloading or playing a catalog download online, Lyra warms its `skd://` keys through `FairPlay::warm_key_sync` so Apple's library caches the key entry in `mpl_db/kvs.sqlitedb`, and records the timestamp in `leases.json`.
   - On restart in Offline Mode (or while any cached lease in `leases.json` is still within `OFFLINE_LEASE_TTL_SECS`), `lyra-fairplay` preserves `mpl_db/kvs.sqlitedb` (`session::preserve_key_store`) instead of deleting it before `drm_init`, allowing cached keys to decrypt pinned catalog tracks without network traffic until Apple's lease expires.

## Verified Apple Android FairPlay `.so` Boundaries

Lyra drives Apple's Android FairPlay libraries (`libstoreservicescore.so`, `libandroidappmusic.so`, `libCoreFP.so`) via `libhybris` using the C++ entry points resolved in `crates/lyra-fairplay/src/android/apple.rs` and `crates/lyra-fairplay/src/android/client.rs`:

- **Key Acquisition & Storage**:
  - `SVFootHillSessionCtrl::getPersistentKey` requests content keys using `"com.apple.streamingkeydelivery"` (`"1"`, `https://play.itunes.apple.com/WebObjects/MZPlay.woa/music/fps`, `"simplified"`, `FAIRPLAY_CERT`) and persists entries in `mpl_db/kvs.sqlitedb`.
  - `SVFootHillSessionCtrl::decryptContext` + `SVFootHillPContext::kdContext()` produce the handle passed to `NfcRKVnxuKZy04KWbdFu71Ou` for CBCS sample decryption.
  - `SVPlaybackLeaseManager` (`requestLease`, `refreshLeaseAutomatically`, `requestAsset`) and `storeservicescore::PurchaseRequest` (`subDownload` bag key when `FairPlay::getSubscriptionStatus` reports state `2` or `3`) handle playback leases and download-eligible HLS manifests.
- **Short-Lived Key TTL (Hours, Not Perpetual Offline Licenses)**:
  - The `"simplified"` FPS key exchange used by `SVFootHillSessionCtrl::getPersistentKey` returns time-limited streaming leases that expire within hours. Previously, Lyra unconditionally deleted `mpl_db/kvs.sqlitedb` on every launch because expired cached keys can fail or produce invalid decryption output.
  - Lyra now tracks cached key freshness conservatively (`OFFLINE_LEASE_TTL_SECS = 4 hours`) in `leases.json`:
    - Tracks within the cached window show **`Available offline`** (with estimated remaining window).
    - Tracks without a cached lease or past the window show **`Needs network to refresh key`**.
    - If a preserved `kvs.sqlitedb` entry fails decryption while back online, `lyra-fairplay` automatically evicts the stale key store (`clear_stale_key_store`), resets FootHill contexts, and re-authorizes seamlessly via Apple's servers.
    - If a catalog track's key is missing or expired while offline, playback stops cleanly and prompts the user to briefly reconnect (disable Offline Mode while online) to refresh the FairPlay key.
- **No DRM Bypass**:
  - Lyra never extracts raw content keys from `libCoreFP.so`, never forges CKC responses, and never writes unencrypted Apple Music catalog audio to disk. Every FairPlay-encrypted track continues to be decrypted exclusively inside Apple's unmodified libraries under an active Apple Music account.
