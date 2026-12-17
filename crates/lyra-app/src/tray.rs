//! System tray icon using Rune's native `rune::tray` backend:
//! `org.kde.StatusNotifierItem` + `com.canonical.dbusmenu` over D-Bus on Linux (works under
//! Wayland and X11), `NSStatusBar` on macOS, and `Shell_NotifyIcon` on Windows.

use rune::AppHandle;
use rune::tray::{Tray, TrayEvent, TrayIcon, TrayItem, TraySpec};

use crate::app::Lyra;
use crate::icons;

/// Snapshot of the player fields reflected in the tray menu and tooltip.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TrayState {
    pub title: String,
    pub artist: String,
    pub playing: bool,
    pub has_track: bool,
    pub can_next: bool,
    pub miniplayer: bool,
}

impl TrayState {
    pub fn track_summary(&self) -> String {
        let title = self.title.trim();
        let artist = self.artist.trim();
        if !self.has_track || title.is_empty() {
            "Not Playing".into()
        } else if artist.is_empty() {
            title.to_string()
        } else {
            format!("{title} — {artist}")
        }
    }

    pub fn tooltip(&self) -> String {
        if !self.has_track || self.title.trim().is_empty() {
            "Lyra".into()
        } else {
            format!("Lyra — {}", self.track_summary())
        }
    }
}

/// Builds the tray context menu for `state`.
pub fn build_menu(state: &TrayState) -> Vec<TrayItem> {
    vec![
        TrayItem::action("now", state.track_summary()).enabled(false),
        TrayItem::Separator,
        TrayItem::action("play-pause", if state.playing { "Pause" } else { "Play" }),
        TrayItem::action("next", "Next").enabled(state.can_next),
        TrayItem::action("prev", "Previous").enabled(state.has_track),
        TrayItem::Separator,
        TrayItem::action("show", "Show Lyra"),
        TrayItem::check("miniplayer", "MiniPlayer", state.miniplayer),
        TrayItem::Separator,
        TrayItem::action("quit", "Quit Lyra"),
    ]
}

/// Renders a crisp rounded-square crimson app icon with a white musical note at `size × size`.
fn render_icon_rgba(size: u32) -> Vec<u8> {
    let mut pixels = vec![0u8; (size * size * 4) as usize];
    let s = size as f32;
    let margin = (s * 0.08).max(1.0);
    let r = (s * 0.24).max(3.0);
    let inner_min = margin + r;
    let inner_max = s - margin - r;

    // Crimson rounded square (`#FA2D48`), anti-aliased along the SDF boundary.
    for y in 0..size {
        for x in 0..size {
            let px = x as f32 + 0.5;
            let py = y as f32 + 0.5;
            let dx = (px.clamp(inner_min, inner_max) - px).abs();
            let dy = (py.clamp(inner_min, inner_max) - py).abs();
            let dist = (dx * dx + dy * dy).sqrt() - r;
            let alpha = (0.5 - dist).clamp(0.0, 1.0);
            if alpha > 0.0 {
                let idx = ((y * size + x) * 4) as usize;
                pixels[idx] = 0xFA;
                pixels[idx + 1] = 0x2D;
                pixels[idx + 2] = 0x48;
                pixels[idx + 3] = (alpha * 255.0).round() as u8;
            }
        }
    }

    // Centered white musical note glyph from Lyra's own vector icon set.
    let glyph_px = ((s * 0.62).round() as u32).clamp(10, size);
    let cov = rune::text::icon_coverage(&icons::NOTE, glyph_px);
    let ox = (size - glyph_px) / 2;
    let oy = (size - glyph_px) / 2;
    for gy in 0..glyph_px {
        for gx in 0..glyph_px {
            let a = cov[(gy * glyph_px + gx) as usize] as f32 / 255.0;
            if a <= 0.0 {
                continue;
            }
            let idx = (((oy + gy) * size + (ox + gx)) * 4) as usize;
            let bg_a = pixels[idx + 3] as f32 / 255.0;
            let out_a = a + bg_a * (1.0 - a);
            if out_a > 0.0 {
                let blend = |fg: f32, bg: f32| -> u8 {
                    ((fg * a + bg * bg_a * (1.0 - a)) / out_a)
                        .round()
                        .clamp(0.0, 255.0) as u8
                };
                pixels[idx] = blend(255.0, pixels[idx] as f32);
                pixels[idx + 1] = blend(255.0, pixels[idx + 1] as f32);
                pixels[idx + 2] = blend(255.0, pixels[idx + 2] as f32);
                pixels[idx + 3] = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    pixels
}

pub fn build_icon() -> TrayIcon {
    TrayIcon::rgba(32, 32, render_icon_rgba(32)).with_rgba(64, 64, render_icon_rgba(64))
}

/// Live tray handle paired with the last state sent to avoid redundant D-Bus writes.
pub struct TrayController {
    tray: Tray,
    last: TrayState,
}

impl TrayController {
    pub fn start(handle: AppHandle<Lyra>) -> Option<Self> {
        let initial = TrayState::default();
        let spec = TraySpec::new(lyra_core::DESKTOP_ID, "Lyra", build_icon())
            .tooltip(initial.tooltip())
            .icon_name(lyra_core::DESKTOP_ID)
            .menu(build_menu(&initial));

        let tray = match Tray::new(spec, move |ev| match ev {
            TrayEvent::Activate { token } => {
                if let Some(tok) = token {
                    handle.activate(tok);
                }
                handle.open();
                handle.focus();
            }
            TrayEvent::Menu(id) => match id.as_str() {
                "play-pause" => handle.update(|s, _| s.toggle_play()),
                "next" => handle.update(|s, _| s.next()),
                "prev" => handle.update(|s, _| s.prev()),
                "show" => {
                    handle.open();
                    handle.focus();
                }
                "miniplayer" => handle.update(|s, tx| s.toggle_miniplayer(tx)),
                "quit" => handle.quit(),
                _ => {}
            },
            TrayEvent::MenuOpened | TrayEvent::HostChanged(_) | TrayEvent::FilesDropped(_) => {}
            _ => {}
        }) {
            Ok(t) => t,
            Err(e) => {
                log::warn!("system tray unavailable: {e:?}");
                return None;
            }
        };

        Some(Self {
            tray,
            last: initial,
        })
    }

    /// Updates the tray tooltip and menu only when the state actually changed.
    /// Compares borrowed fields first so steady-state polls perform zero allocations.
    pub fn sync_parts(
        &mut self,
        title: &str,
        artist: &str,
        playing: bool,
        has_track: bool,
        can_next: bool,
        miniplayer: bool,
    ) {
        if self.last.playing == playing
            && self.last.has_track == has_track
            && self.last.can_next == can_next
            && self.last.miniplayer == miniplayer
            && self.last.title == title
            && self.last.artist == artist
        {
            return;
        }
        self.last.title.clear();
        self.last.title.push_str(title);
        self.last.artist.clear();
        self.last.artist.push_str(artist);
        self.last.playing = playing;
        self.last.has_track = has_track;
        self.last.can_next = can_next;
        self.last.miniplayer = miniplayer;
        self.tray.set_tooltip(self.last.tooltip());
        self.tray.set_menu(build_menu(&self.last));
    }
}

#[cfg(test)]
mod tests {
    use rune::tray::TrayItem;

    use super::{TrayState, build_menu, render_icon_rgba};

    #[test]
    fn tray_menu_reflects_playback_and_miniplayer_state() {
        let idle = TrayState::default();
        assert_eq!(idle.tooltip(), "Lyra");
        let items = build_menu(&idle);
        assert!(matches!(
            &items[0],
            TrayItem::Action { label, enabled: false, .. } if label == "Not Playing"
        ));
        assert!(matches!(
            &items[2],
            TrayItem::Action { id, label, .. } if id == "play-pause" && label == "Play"
        ));

        let playing = TrayState {
            title: "Midnight City".into(),
            artist: "M83".into(),
            playing: true,
            has_track: true,
            can_next: true,
            miniplayer: true,
        };
        assert_eq!(playing.tooltip(), "Lyra — Midnight City — M83");
        let items = build_menu(&playing);
        assert!(matches!(
            &items[0],
            TrayItem::Action { label, enabled: false, .. } if label == "Midnight City — M83"
        ));
        assert!(matches!(
            &items[2],
            TrayItem::Action { id, label, .. } if id == "play-pause" && label == "Pause"
        ));
        assert!(matches!(
            &items[7],
            TrayItem::Check { id, checked: true, .. } if id == "miniplayer"
        ));
    }

    #[test]
    fn tray_icon_bitmap_has_crimson_badge_and_white_note() {
        let rgba = render_icon_rgba(32);
        assert_eq!(rgba.len(), 32 * 32 * 4);
        let opaque = rgba
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|p| p[3] > 200)
            .count();
        assert!(opaque > 400, "expected filled badge, got {opaque} px");
        let bright_white = rgba
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|p| p[0] > 230 && p[1] > 230 && p[2] > 230 && p[3] > 200)
            .count();
        assert!(
            bright_white > 10,
            "expected white note pixels, got {bright_white}"
        );
    }
}
