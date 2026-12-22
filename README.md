<div align="center">

<img src="packaging/lyra.svg" width="96" height="96" alt="Lyra icon" />

# Lyra

**A native Apple Music app for Linux that plays Hi-Res Lossless audio.**

[![Latest Release](https://img.shields.io/github/v/release/vekhyat/lyra?style=for-the-badge&color=FA233B&label=Download)](https://github.com/vekhyat/lyra/releases/latest)
[![CI](https://img.shields.io/github/actions/workflow/status/vekhyat/lyra/ci.yml?branch=main&style=for-the-badge&label=CI)](https://github.com/vekhyat/lyra/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue?style=for-the-badge)](LICENSE)
[![Platform](https://img.shields.io/badge/Linux-x86__64%20%7C%20aarch64%20(experimental)-1f2937?style=for-the-badge)](#install)
[![Support Lyra on Buy Me a Coffee](https://img.shields.io/badge/Support_Lyra-41414A?style=for-the-badge&logo=buymeacoffee&logoColor=FFDD00)](https://buymeacoffee.com/vekhyat)

[Install](#install) · [Getting started](#getting-started) · [Features](#features) ·
[Screenshots](#screenshots) · [Roadmap](#roadmap) · [FAQ](#faq) · [For developers](#for-developers)

<br />

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/screenshots/home-playing.png" />
  <source media="(prefers-color-scheme: light)" srcset="assets/screenshots/home-light.png" />
  <img src="assets/screenshots/home-playing.png" alt="Lyra Home view playing 24-bit/192 kHz ALAC" width="100%" />
</picture>

</div>

---

Lyra is a desktop app for Apple Music on Linux. It plays Lossless and Hi-Res Lossless
audio at up to 24-bit/192 kHz straight to PipeWire. It shows word-by-word lyrics in sync
with the song, downloads songs, albums and playlists, and draws its interface on the GPU.
Lyra is a native Rust program, not a website in a browser wrapper or an Electron app.

> [!IMPORTANT]
> Lyra is an independent, unofficial client. Apple Inc. does not make, support or
> endorse it. You need an active Apple Music subscription to stream music. Lyra comes
> with no warranty.

## Install

Prebuilt Lyra releases currently target 64-bit **`x86_64`** Linux desktops that use
PipeWire, such as Ubuntu 24.04 or later, Fedora, Arch, CachyOS, Linux Mint and Pop!_OS.

> [!NOTE]
> **Linux ARM64 (`aarch64`) is Experimental / build-from-source only** until CI release
> artifacts and end-to-end hardware playback are verified. Experimental support includes
> 16 KiB-page ARM64 kernels such as Apple Silicon Linux — see
> [`android/aarch64/README.md`](android/aarch64/README.md) and
> [Building from source](#for-developers).

### One-line install

This is the recommended way to install Lyra. Open a terminal, paste this command and
press Enter.

```bash
curl -fsSL https://raw.githubusercontent.com/vekhyat/lyra/main/install.sh | bash
```

The installer downloads the latest release and checks it against the release's
SHA256SUMS file. It then installs Lyra in your home folder and adds it to your
application menu.

Lyra can update itself. When a new release is out, open Settings and go to Software
update. Lyra downloads the release, checks it against SHA256SUMS and replaces the
installed copy. This works for the one-line install and for the AppImage. Running the
install command again also updates Lyra.

To uninstall Lyra, run the command below. It leaves your account and settings in
`~/.config/lyra`.

```bash
curl -fsSL https://raw.githubusercontent.com/vekhyat/lyra/main/install.sh | bash -s -- --uninstall
```

### AppImage

The AppImage needs no terminal.

1. Download `Lyra-<version>-x86_64.AppImage` from the
   [latest release](https://github.com/vekhyat/lyra/releases/latest) page.
2. Right-click the file, open Properties and turn on Executable as Program. Some file
   managers call this setting Allow executing file as program.
3. Double-click the file to open Lyra. You don't need to install `libfuse2`.

### Arch Linux & CachyOS (AUR)

Ready-to-build AUR packages (`lyra-bin` for prebuilt `x86_64` releases and `lyra-git` for
building from source on `x86_64` and experimental `aarch64`) are provided in
[`packaging/aur/`](packaging/aur/README.md). See
[`packaging/aur/README.md`](packaging/aur/README.md) for `makepkg -si` instructions,
PipeWire runtime dependencies, `lyra-cli`, and FairPlay first-run setup.

## Getting started

1. Open Lyra from your application menu, or double-click the AppImage.
2. On the first launch, Lyra downloads the audio playback libraries, about 65 MB, and
   checks them. A progress bar shows the download, which takes about 10 seconds.
3. Open Settings, go to Apple Music and sign in with your Apple ID and password. If
   Apple asks for a code, enter the 6-digit code from your Apple device.

## Features

- Lyra streams ALAC at up to 24-bit/192 kHz and Dolby Atmos (7.1.4 Spatial Audio
  binaural HRTF for headphones or discrete 5.1 / 7.1 surround) straight to PipeWire.
  You can choose the audio output, Spatial Audio mode, true gapless playback,
  adjustable crossfade, **AutoMix (Beta)** beat-aligned blending, Sound Check (EBU R128
  loudness normalisation), and a 10-band equalizer with presets in Settings.
- The interface runs natively on Wayland and X11 and draws on the GPU. It includes
  Light, Dark and System modes, built-in and custom JSON themes
  (`~/.config/lyra/themes/*.json`), OKLCH contrast-clamped custom accent hex colors,
  compact MiniPlayer modes, and settings that reduce motion and transparency.
- You can browse Home, New, Radio with live stations, Search (with instant local
  library & recent suggestions), Artists, Albums (with popular-song star markers),
  Songs (with unplayed dots for newly added library tracks), Made for You, Favorite
  Songs, and Playlists (with inside-playlist sort/filter, Grid/List view toggle,
  rule-based **Smart Playlists (Beta)**, and a **Duplicate Finder (Beta)**).
- Word-by-word lyrics follow the song in a side drawer or in the full-screen Now Playing
  view, complete with real-time **Sing-Along (Beta)** vocal reduction controls right next
  to synced lyrics. The full-screen view takes its colours from the album art.
- Continuous AutoPlay uses persisted recently-heard deduplication, artist diversity
  spacing, skip-triggered re-seeding, and multi-tier fallback suggestions. Optional
  **Last.fm scrobbling (Beta)** is built into Settings with keyring storage and offline
  queuing.
- On a slow connection, Lyra switches to a lower stream quality instead of stopping, and
  it switches back when the connection recovers. It loads the next track in advance and
  caches streams on disk.
- You can download songs, albums, playlists, and personal library uploads. Uploaded
  unencrypted tracks, downloaded cover art, and Downloaded library browsing work with
  zero network connection in **Offline Mode (Beta)**, and cached FairPlay leases are
  preserved offline for up to ~4 hours until they expire (see
  [`OFFLINE_PLAYBACK.md`](OFFLINE_PLAYBACK.md) for full details).
- **Command-line & terminal mode (`lyra-cli`)**: control a running Lyra desktop window
  over MPRIS2 / `org.lyra.Control` D-Bus, or browse, search, and play music headlessly
  with standalone CLI playback (Beta) and an **Interactive TUI (Beta)** (`lyra-cli tui`).
- Media keys and lock-screen controls work through MPRIS2. Lyra also has tray controls,
  track notifications, and hardened local permissions/updater/IPC security (documented
  in [`SECURITY_AUDIT.md`](SECURITY_AUDIT.md)).
- Turn on **Settings → Desktop & MiniPlayer → Discord Rich Presence** to show the
  current song, artist, cover art and progress on your Discord profile. Open the
  Discord desktop app and allow activity sharing in Discord. Lyra reconnects
  automatically. Sharing is off by default and stops when you pause. Personal
  uploads without a catalog match stay private.

## Screenshots

<table>
  <tr>
    <td width="50%">
      <img src="assets/screenshots/now-playing.png" alt="Full-screen Now Playing with synced word-by-word lyrics" />
      <p align="center"><sub>Full-screen Now Playing with word-by-word lyrics</sub></p>
    </td>
    <td width="50%">
      <img src="assets/screenshots/lyrics-drawer.png" alt="Album view with Hi-Res Lossless badge and live lyrics drawer" />
      <p align="center"><sub>Album view with the Hi-Res Lossless format and the lyrics drawer</sub></p>
    </td>
  </tr>
  <tr>
    <td width="50%">
      <img src="assets/screenshots/equalizer.png" alt="Settings and 10-band equalizer" />
      <p align="center"><sub>Settings and the 10-band equalizer</sub></p>
    </td>
    <td width="50%">
      <img src="assets/screenshots/home-light.png" alt="Light theme" />
      <p align="center"><sub>Light theme</sub></p>
    </td>
  </tr>
</table>

## Roadmap

These features are planned or completed. None of the remaining items has a release date
yet, and the order may change. To suggest a feature, or to ask for one of these sooner,
open a [feature request](https://github.com/vekhyat/lyra/issues/new?template=feature_request.yml).

### Playback and sound

- [x] True gapless playback, so live albums, DJ mixes and classical works play with no
  silence between tracks.
- [x] Crossfade between songs, with an adjustable length.
- [x] AutoMix (Beta), which blends the end of one song into the start of the next.
- [x] Loudness normalisation, so every track plays at a similar volume.

### Listening and discovery

- [x] Better recommendations for autoplay and suggestions.
- [x] Sing-Along (Beta) mode that lowers the vocals so you can sing to the synced lyrics.
- [x] Last.fm scrobbling (Beta), wired into Settings with keyring storage and offline queuing.

### Library and playlists

- [x] Smart playlists (Beta) that fill themselves from rules you set, such as genre, artist,
  play count or date added.
- [x] Duplicate finder (Beta) that shows repeated songs in a playlist or the library and lets
  you remove them.
- [x] A dot next to songs you added but haven't played yet.
- [x] A marker for an album's popular songs, as in Apple Music.
- [x] Sorting and filtering inside a playlist, and a choice of list or grid on the
  Playlists page.

### Offline and platforms

- [x] Offline Mode (Beta) and playing downloads with no network connection (100% zero-network
  for uploaded library tracks & Downloaded browsing/art, plus short-term ~4-hour cached
  FairPlay lease retention while valid; see [`OFFLINE_PLAYBACK.md`](OFFLINE_PLAYBACK.md)).
- [x] A command-line mode (`lyra-cli`) for D-Bus remote control, standalone playback (Beta),
  and an Interactive TUI (Beta) from a terminal, with no window.
- [ ] Prebuilt Linux ARM64 (`aarch64`) CI releases (currently Experimental / build-from-source).
- [ ] A Windows app.

### Customisation and security

- [x] Custom themes and custom accent hex colours, in addition to the Light, Dark and
  System themes.
- [x] A full security review and hardening pass (see [`SECURITY_AUDIT.md`](SECURITY_AUDIT.md)).

## FAQ

<details>
<summary><strong>Why does Lyra download about 65 MB on first launch?</strong></summary>

Lyra decrypts Apple Music streams with Apple's Android FairPlay libraries. Lyra can't
legally include those libraries in its release downloads. On the first launch it
downloads them from the commit pinned in
[`android/fairplay-libs.lock`](android/fairplay-libs.lock), checks each file's SHA-256
checksum and saves the files to `~/.config/lyra/fairplay/rootfs/system/lib64`. To repair
them later, run `~/.local/lib/lyra/fetch-fairplay-libs.sh`.

</details>

<details>
<summary><strong>Where does Lyra store my login and settings?</strong></summary>

- Lyra saves your library credentials in the system keyring through the Secret Service
  API. Without a keyring, it saves them to `~/.config/lyra/credentials.json` with mode
  `0600`, so only your user can read the file.
- Lyra keeps your Apple Music playback session in `~/.config/lyra/fairplay/files`.
- Uninstalling Lyra never deletes `~/.config/lyra`.

</details>

<details>
<summary><strong>How do I check the sample rate that reaches my DAC?</strong></summary>

While a lossless track plays, run `pw-top` and compare Lyra's stream format with the
format of your audio sink. For a USB DAC, you can also read
`/proc/asound/card*/pcm*p/sub*/hw_params`. If another app plays on the same output,
PipeWire may keep that app's sample rate. The standalone `lyra-audio` tool can request
an exclusive link to the device with `--exclusive`. The Lyra app has no exclusive mode
yet.

</details>

## Support Lyra

Lyra is free and open source under the MIT License. If it works well for you and you'd
like to support its development, you can send a tip on [Buy Me a Coffee](https://buymeacoffee.com/vekhyat).

You can also help by reporting bugs, suggesting features or opening a pull request.

---

## For developers

Lyra is written in Rust, edition 2024. It uses [Rune](https://github.com/anomalyco/rune)
to draw the UI on the GPU, [Symphonia](https://github.com/pdeljanov/Symphonia) to decode
ALAC and AAC, and [PipeWire](https://pipewire.org) for audio output. It uses
[libhybris](https://github.com/libhybris/libhybris) to run Apple's Android FairPlay
libraries inside the Lyra process.

<details>
<summary><strong>Building from source on Ubuntu, Debian, Arch and Fedora</strong></summary>

Install the Rust toolchain pinned in [`rust-toolchain.toml`](rust-toolchain.toml), then
install your distribution's native libraries.

```bash
# Ubuntu / Debian
sudo apt-get install -y build-essential pkg-config \
  libpipewire-0.3-dev libclang-dev libxkbcommon-dev libwayland-dev libx11-dev \
  libvulkan-dev libfontconfig1-dev

# Arch Linux
sudo pacman -S base-devel pipewire clang libxkbcommon wayland libx11 \
  vulkan-icd-loader fontconfig

# Fedora
sudo dnf install gcc gcc-c++ make pkg-config \
  pipewire-devel clang-devel libxkbcommon-devel wayland-devel libX11-devel \
  vulkan-loader-devel fontconfig-devel
```

Clone the repository and build it.

```bash
git clone https://github.com/vekhyat/lyra.git
cd lyra

make build     # build release binaries into dist/lyra/
make run       # launch ./dist/lyra/lyra
make install   # install into ~/.local (override with PREFIX=/usr/local)
make package   # create dist/Lyra-<version>-<arch>.tar.gz and .AppImage
make dev       # run on offline mock data (no Apple account needed)
make clean     # remove build output (scripts/clean.sh --all also cleans target/)
```

Before you open a pull request, run `scripts/lint.sh`. It checks C formatting,
`rustfmt`, `clippy -D warnings` and shell syntax.

</details>

<details>
<summary><strong>Workspace layout</strong></summary>

```text
crates/
  lyra-core       Domain types, Catalog and Playback traits, offline mock data
  lyra-apple      Apple Music API: catalog, search, library, radio, lyrics, artwork
  lyra-player     Playback coordinator, adaptive quality, downloads, FairPlay control
  lyra-stream     Safe-Rust HLS selection, fMP4 parsing, CBCS decryption, media cache
  lyra-fairplay   In-process FairPlay driver over libhybris
  lyra-audio      Symphonia ALAC/AAC decoder, PipeWire output, standalone CLI
  lyra-mpris      MPRIS2 and org.lyra.Control D-Bus media controls
  lyra-scrobble   Last.fm API 2.0 scrobbling with offline queue (integrated in Settings, Beta)
  lyra-app        The `lyra` binary and GPU-accelerated Rune UI
  lyra-cli        The `lyra-cli` D-Bus controller, headless player, and Interactive TUI (Beta)
android/          libhybris runtime, linker shim, Android stubs, pinned FairPlay lockfile
packaging/        Linux desktop entry, scalable SVG icon, and Arch/CachyOS AUR PKGBUILDs
scripts/          Build, packaging, installation, FairPlay setup, and lint scripts
install.sh        One-line release installer for end users
```

[`crates/README.md`](crates/README.md) describes what each crate provides.
[`crates/lyra-audio/README.md`](crates/lyra-audio/README.md) documents the standalone
audio CLI.

</details>

### References

- [Adam](https://github.com/silentone12725/Adam-desktop) (MIT, © 2026 SilentOne): the FairPlay library lock file and fetch
  script, and the Apple sign-in attempt limiter, are derived from Adam. See [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
- [SADIE II Database](https://zenodo.org/records/10886409) (Apache-2.0, University of York Audio Lab) and OpenJOC (Apache-2.0): used for E-AC-3 / Dolby Atmos JOC decoding and 7.1.4 binaural HRTF rendering. See [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).

### Contributing, security and license

- To contribute, read [CONTRIBUTING.md](CONTRIBUTING.md).
- To report a security issue privately, follow [SECURITY.md](SECURITY.md).
- Release notes are in [CHANGELOG.md](CHANGELOG.md).
- Lyra uses the [MIT License](LICENSE). `android/libhybris-core.so` and
  `android/hybris-linker/q.so` use the Apache-2.0 license, as
  [`android/NOTICE`](android/NOTICE) explains.
