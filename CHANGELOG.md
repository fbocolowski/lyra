# Changelog

All notable changes to Lyra are documented in this file.

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this
project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.5.0] - 2026-12-19

### Added
- Dolby Atmos and 7.1.4 Spatial Audio playback. Turn on **Settings → Playback → Dolby Atmos** and choose **Headphone Spatial Audio** (`Auto`, `On`, or `Off`) for 7.1.4 binaural HRTF on headphones and USB DACs, or discrete 5.1 / 7.1 surround output on multichannel PipeWire sinks.
- Clickable artist and album links in the bottom playbar, Full-Screen Now Playing, track rows, and Track Info sheet, resolving missing catalog IDs on demand.
- Top Picks for You shelf on Home via Apple Music listen-now recommendations.

### Changed
- Faster song startup, seeking, and controls: playback dispatches immediately, audio prefill drops from 125 ms to ~42 ms (two PipeWire quantums), pause/stop/volume/EQ controls wake via PipeWire channels in under 0.05 ms, fallback stream resolution runs in a single pass, and first-packet stream startup is 35% faster with 71% less peak heap.
- Lower CPU, memory, and disk overhead across all crates: 3.87× faster CBCS 1:9 decryption with 9.95× less RAM, 1.63× faster 10-band EQ rendering, 12.5× fewer inactive PipeWire wakeups, zero periodic UI wakeups when paused or idle, virtualized library and tracklist scrolling, streaming Apple Music JSON parsing, debounced settings persistence, and a 48 MiB artwork cache cap.
- Playbar, Full-Screen Now Playing, and MiniPlayer subtitles use a middle dot (`·`) separator instead of an em-dash and keep artist names visible ahead of long album titles.

### Fixed
- Windowed error paths now exit cleanly via `_exit` to avoid native teardown aborts.

## [0.4.4] - 2026-12-18

### Added
- Turn on Discord Rich Presence in Settings → Desktop & MiniPlayer to share the current song, artist, artwork, progress and an Apple Music link. Sharing is off by default and clears when you pause or stop. Uploads without a catalog match stay private.
- Choose Apple Music, Lyra or None under Settings → Appearance → Sidebar logo. None puts Search and the sidebar button on the same row.

### Changed
- The sidebar gives Search more room below the logo and aligns its rounded corners with the panel.

## [0.4.3] - 2026-12-18

### Added
- Choose red, orange, green, blue, purple or pink in Settings → Appearance. Lyra remembers your accent color across restarts and adjusts it for light and dark themes.

### Changed
- The Autoplay infinity button uses your accent color when active and a neutral background when off. Clear Queue sits beside the songs it clears.
- Drag anywhere on an upcoming song to reorder it, just like a playlist in the sidebar. Other songs move aside as you drag. Click to play or use the “…” menu as before.

## [0.4.1] - 2026-12-18

### Added
- Drag a song by its handle to reorder it within Playing Next or AutoPlay without interrupting playback.

## [0.4.0] - 2026-12-18

### Added
- Clear Queue keeps the current song playing and preserves history. It turns off repeat and pauses AutoPlay until you add music. Use the “…” menu to move a song up, down, next or to the end, or remove it from the queue. Station queues stay in order.
- Lyra now reports plays to Apple Music for Recently Played and recommendations. This is on by default. Turn off Use listening history in Settings to stop reporting and clear pending plays.
- Songs uploaded to iCloud Music Library without an Apple Music match now play in AAC, ALAC and MP3 formats.
- Full-screen Now Playing has a "…" button with the same menu as a song row, and the artist and album names under the title open their pages.

### Changed
- The sign-in screen explains how to get a verification code if the prompt doesn’t appear.
- Uploaded songs play as they download and count toward the media cache limit. Seeks fetch only the ranges they need when the server supports them. Otherwise Lyra reads ahead and caches the intervening audio. Lyra prebuffers the next song after an upload too.

### Fixed
- If an upload link expires during playback or a seek, Lyra requests a fresh link once and resumes at the same byte.
- Uploaded songs show their actual codec and ALAC bit depth. Damaged packets preserve playback position, and sustained corruption shows a playback error.
- Lyra skips catalog lyrics, favourite actions, and lossless upgrades for uploads without a catalog match.
- The README and this changelog said Lyra scrobbles to Last.fm. It doesn't yet: the Last.fm code in `lyra-scrobble` isn't used by the app.
- Unreleased and unavailable songs are dimmed and skipped during playback and downloads. Upcoming songs show their release date when known.
- Shuffle now picks a random first song and stays on when you select a song. Play on an album or playlist restores the listed order.
- The GNOME dock can match Lyra to its name and icon even when the desktop session cannot find the launcher on its PATH.
- The computer no longer suspends on its own while a song is playing. The screen still turns off and locks as usual, and choosing Suspend or closing the lid still works. This covers GNOME, KDE Plasma, Xfce and systemd's idle action.
- Library songs whose album was re-released by its label play again. Lyra used the song's original catalog id, which Apple removes, instead of the id of the current release.

## [0.3.0] - 2026-12-16

### Added
- The play button on album, playlist and station cards plays the item instead of opening it. Albums and playlists you have not opened yet load first. Play and Shuffle in their context menus now work too.
- Lyra pauses when the output it is playing on is unplugged, such as wired or Bluetooth headphones or a USB DAC, and shows which output was disconnected. Press play to continue from the same spot on the output that is available.
- Each recent search has a button that removes it.
- The README has a roadmap of planned features.

### Changed
- Songs start sooner. Lyra decrypts and decodes audio as it downloads instead of waiting for each whole fragment, and it loads the track license after the first seconds are buffered.
- The next track starts downloading once the current one has 30 seconds buffered. Previous, repeat and replaying a recent song reuse the track lookup instead of asking Apple again.
- Playback uses less CPU and memory. The decoder wakes 25 times a second instead of 500, Lyra buffers about a minute of audio ahead instead of up to 32 MiB, and it skips lyric updates while the lyrics are hidden.
- With no output chosen in Settings, Lyra follows the system default output, including when it changes in the middle of a song.
- Recent searches are saved when you open or play a result, not only when you press Enter.
- Lyra has a new app icon.

### Fixed
- Lyra could play to two PipeWire outputs at once.
- A slow PipeWire no longer delays the start of a song when an output is chosen in Settings.
- The README no longer says that downloads play offline or that the app has an exclusive DAC mode.

## [0.2.0] - 2026-12-16

### Added
- In-app updates. Settings has a Software update card that shows your version, checks GitHub for a newer release (at launch and twice a day, or with Check now), and installs it: the AppImage replaces itself and a one-line install reinstalls into the same folder, both after checking the download against the release's SHA256SUMS. Restart Lyra from the card to use the new version. Builds that can't replace themselves (from source, a package manager, or a read-only folder) link to the release instead. Automatic checks can be turned off.

### Changed
- One sign-in: the Apple ID sign-in now covers playback, your library and lossless. Settings shows a single Apple Music account card at the top, which also downloads the FairPlay libraries when they are missing.
- Playing without a FairPlay session says to sign in with your Apple ID in Settings instead of a generic "not signed in" error, and no longer retries a refused lossless stream as AAC. Thanks to SebastianS2502 (#1).

### Removed
- The web sign-in fallback (`lyra-signin`) and its WebKitGTK/GTK build dependencies.

## [0.1.0] - 2026-12-15

### Added
- Native Linux Apple Music desktop client in Rust with a GPU-accelerated [Rune](https://github.com/anomalyco/rune) UI (`lyra-app`), Light/Dark/System themes, MiniPlayer modes, and responsive sidebar.
- Full Apple Music catalog and library support (`lyra-apple`): Home, New, Radio (including live stations), Search, Library (Recently Added, Artists, Albums, Songs, Made for You, Downloaded), Favorite Songs, playlist creation/management, and synchronized word-by-word TTML lyrics.
- Pure-Rust FairPlay driver (`lyra-fairplay`) loading Apple's Android libraries via libhybris for in-process Apple ID + 2FA sign-in, playback leases, key contexts, and CBCS sample decryption.
- Hi-Res Lossless ALAC playback up to 24-bit/192 kHz directly to PipeWire (`lyra-audio`, `lyra-stream`, `lyra-player`), with an audio output picker listing playable sinks and optional exclusive mode.
- Adaptive streaming quality: starts on 256 kbps AAC on slow links and upgrades to lossless when bandwidth recovers, or steps down seamlessly mid-track without stalling, with next-track prefetching.
- Encrypted media caching and offline track/album/playlist downloads with instant cached startup views.
- Guided first-run setup screen that automatically downloads and SHA-256-verifies Apple's FairPlay libraries with live progress.
- Linux desktop integration: MPRIS2 D-Bus media controls (`lyra-mpris`), system tray controls, 10-band equalizer, and fallback WebKitGTK sign-in helper (`lyra-signin`).
- One-line installer (`install.sh`), portable AppImage, release tarball with desktop integration, and automated CI/release verification.
