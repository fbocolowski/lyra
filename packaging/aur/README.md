# Arch Linux & CachyOS AUR Packaging

This directory contains ready-to-publish Arch User Repository (AUR) packaging files for
Lyra on Arch Linux, CachyOS, EndeavourOS, and other Arch-based distributions (`x86_64`
prebuilt releases via `lyra-bin`, and `x86_64` / experimental `aarch64` source builds via
`lyra-git`).

## Package names

| Directory | AUR package | Installs from |
| --- | --- | --- |
| [`lyra-bin/`](lyra-bin/) | `lyra-bin` | Prebuilt GitHub Release tarball (`Lyra-<version>-x86_64.tar.gz`, `x86_64` only until ARM64 release assets are published) |
| [`lyra-git/`](lyra-git/) | `lyra-git` | Builds latest `main` directly from source via `scripts/build-lyra.sh` (`x86_64` and experimental `aarch64`) |

> **Why `lyra-bin` and `lyra-git` (and not `lyra-music-bin`)?**
> An unrelated project already uses the name `lyra-music-bin` on the AUR. Naming these
> packages `lyra-bin` and `lyra-git` avoids any naming collision with unrelated AUR
> packages. (`lyra-git` provides both `lyra` and `lyra-cli`; `lyra-bin` will also provide
> `lyra-cli` starting with the first release tarball that bundles it.)

## Building and installing locally with `makepkg`

### Prebuilt release (`lyra-bin`)

```bash
cd packaging/aur/lyra-bin
makepkg -si
```

> **Maintainer note:** Before publishing a new release to the AUR, bump `pkgver`, replace
> `'SKIP'` in `sha256sums_x86_64` with the hash from the release's `SHA256SUMS` asset,
> add `'lyra-cli'` to `provides=()` once the release tarball bundles `lyra-cli`, and
> regenerate `.SRCINFO` with `makepkg --printsrcinfo > .SRCINFO`.

### From source (`lyra-git`)

```bash
cd packaging/aur/lyra-git
makepkg -si
```

> Note: Building `lyra-git` requires a Rust toolchain matching [`rust-toolchain.toml`](../../../rust-toolchain.toml).
> If your system `rust` package is older, install `rustup` so `cargo` automatically uses
> the pinned toolchain.

## Runtime dependencies

- **Required:** `pipewire`, `glibc`, `gcc-libs`, `vulkan-icd-loader`, `libxkbcommon`,
  `fontconfig`, `libx11`, `hicolor-icon-theme`
  - PipeWire is required for direct ALAC/AAC and Dolby Atmos audio output (Arch and
    CachyOS ship PipeWire by default).
  - Vulkan is used by Lyra's GPU-accelerated UI (`vulkan-icd-loader` plus your GPU's
    Vulkan driver such as `vulkan-radeon`, `vulkan-intel`, `nvidia-utils`, or
    `vulkan-asahi`).
- **Optional:**
  - `libsecret` — system keyring storage for Apple Music and Last.fm credentials
  - `xdg-desktop-portal` — Wayland file pickers and opening external links

## What gets installed

- `/usr/lib/lyra/` — `lyra`, `lyra-cli`, `libhybris-core.so`, `hybris-linker/q.so`,
  `android-stubs/`, `fetch-fairplay-libs.sh`, `fairplay-libs.lock`, `NOTICE.libhybris`
- `/usr/bin/lyra` & `/usr/bin/lyra-cli` — symlinks into `/usr/lib/lyra/`
- `/usr/share/applications/lyra.desktop` — application menu launcher (`Exec=/usr/bin/lyra %U`)
- `/usr/share/icons/hicolor/` — scalable SVG and 64/128/256/512 px PNG icons
- `/usr/share/licenses/<pkgname>/` — MIT `LICENSE`, `THIRD_PARTY_NOTICES.md`, and `NOTICE.libhybris`

Because `/usr/lib/lyra` is owned by `pacman` (read-only for normal users), Lyra detects
the install as system-managed and disables its built-in self-updater; upgrades are
handled cleanly through `pacman` / your AUR helper.

## Terminal control (`lyra-cli`)

Both packages install `lyra-cli` alongside the desktop app:

- Control a running desktop instance over D-Bus / MPRIS2 (`lyra-cli status`,
  `lyra-cli play`, `lyra-cli pause`, `lyra-cli next`, etc.)
- Launch the interactive terminal UI (`lyra-cli tui`)

## First-run FairPlay setup

Apple's Android FairPlay libraries are proprietary and cannot be redistributed inside
the AUR package. On first launch, Lyra automatically downloads and SHA-256-verifies them
into `~/.config/lyra/fairplay/rootfs/system/lib64` using the lockfile pinned for your
architecture (`x86_64` or `aarch64`).

You can also run the helper manually at any time (for example, to pre-seed or repair
the libraries):

```bash
/usr/lib/lyra/fetch-fairplay-libs.sh
```
