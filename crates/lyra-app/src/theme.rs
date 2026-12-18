//! Lyra's visual system: neutral macOS-style dark & light themes, selectable accents,
//! restrained typography, and artwork palettes used only for full-screen Now Playing.

use lyra_core::Artwork;
use rune::tok::TextStyle;
use rune::{Color, Spring, oklch};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Accent {
    #[default]
    Red,
    Orange,
    Green,
    Blue,
    Purple,
    Pink,
}

impl Accent {
    pub const OPTIONS: [(Self, &'static str); 6] = [
        (Self::Red, "Red"),
        (Self::Orange, "Orange"),
        (Self::Green, "Green"),
        (Self::Blue, "Blue"),
        (Self::Purple, "Purple"),
        (Self::Pink, "Pink"),
    ];

    // Solid controls use white glyphs. Text needs a lighter shade on dark surfaces.
    pub fn colors(self, dark: bool) -> (Color, Color) {
        let (fill, light_text, dark_text) = match self {
            Self::Red => (if dark { 0xFA2D48 } else { 0xE8243E }, 0xC91430, 0xFF7183),
            Self::Orange => (0xC55305, 0xA34200, 0xFFA456),
            Self::Green => (0x148354, 0x096943, 0x53D99A),
            Self::Blue => (0x1470DB, 0x075BBF, 0x69AEFF),
            Self::Purple => (0x8451D4, 0x6C35B9, 0xBE98FF),
            Self::Pink => (0xCE317F, 0xAC1F68, 0xFF83BC),
        };
        (
            Color::srgb(fill),
            Color::srgb(if dark { dark_text } else { light_text }),
        )
    }
}

/// All surface, border, text and accent tokens for the current appearance (dark or light).
#[derive(Clone, Copy, Debug)]
pub struct Theme {
    pub dark: bool,
    pub hair: f32,
    /// Solid content background (`#1E1E1E` dark / `#FFFFFF` light).
    pub bg: Color,
    /// Grouped cards, popovers, search box.
    pub surface: Color,
    /// Recessed input / segmented track surface.
    pub surface_alt: Color,
    /// Neutral rounded-rect selection fill in the sidebar.
    pub sidebar_sel: Color,
    /// Subtle alternating row fill in track lists.
    pub row_alt: Color,
    pub hover: Color,
    pub press: Color,
    /// Primary hairline divider (toolbar bottom, sidebar right, page header).
    pub sep: Color,
    /// Lighter hairline divider between track rows.
    pub sep_subtle: Color,
    /// Subtle 1 px border around album artwork.
    pub art_border: Color,
    /// Monochrome outlined badge border (Lossless / Hi-Res / Atmos).
    pub badge_border: Color,
    pub text: Color,
    pub text2: Color,
    pub text3: Color,
    /// Neutral control background (switches off, secondary buttons).
    pub control: Color,
    /// Slider / scrubber unfilled track.
    pub track: Color,
    /// Accent fill for Play / Shuffle buttons, progress fill, active switches.
    pub accent: Color,
    /// Accent tuned for text, artist links, sidebar icons and active lyric highlights.
    pub accent_text: Color,
    pub shadow: Color,
    pub shadow_soft: Color,
    pub green: Color,
    pub amber: Color,
    pub red: Color,
    /// Liquid Glass chrome (sidebar, player capsule, floating buttons, inspector).
    pub glass: Glass,
}

/// Tokens for the Liquid Glass chrome. `solid` is set under Reduce Transparency: panels then
/// draw an opaque fill with the same rim and shadow, and no backdrop blur.
#[derive(Clone, Copy, Debug)]
pub struct Glass {
    pub solid: bool,
    /// Tint over the blurred backdrop for large panels (sidebar, inspector).
    pub panel: Color,
    /// Heavier tint for the player capsule, so its text stays legible over busy artwork.
    pub bar: Color,
    /// Small floating capsule buttons.
    pub button: Color,
    /// Opaque fallback under Reduce Transparency.
    pub opaque: Color,
    /// Specular rim: lit top edge fading to a faint bottom edge.
    pub rim_top: Color,
    pub rim_bottom: Color,
    /// Inner top highlight (inset shadow) that reads as the glass's thickness.
    pub sheen: Color,
    /// Contact and ambient drop shadows.
    pub contact: Color,
    pub ambient: Color,
    /// Backdrop filter: saturation and brightness lift of what is seen through the glass.
    pub saturate: f32,
    pub brighten: f32,
    /// Selection fill inside glass (sidebar rows, toggled buttons).
    pub sel: Color,
    pub hover: Color,
}

impl Theme {
    /// Opaque chrome for Reduce Transparency.
    pub fn solid_chrome(mut self) -> Self {
        self.glass.solid = true;
        self
    }

    pub fn resolve(dark: bool, scale: f32, color: Accent) -> Self {
        let (accent, accent_text) = color.colors(dark);
        let hair = (1.0 / scale.max(1.0)).min(1.0);
        if dark {
            Self {
                dark: true,
                hair,
                bg: Color::srgb(0x1E1E1E),
                surface: Color::srgb(0x272729),
                surface_alt: Color::srgb(0x1C1C1E),
                sidebar_sel: Color::WHITE.alpha(0.11),
                row_alt: Color::WHITE.alpha(0.028),
                hover: Color::WHITE.alpha(0.06),
                press: Color::WHITE.alpha(0.10),
                sep: Color::WHITE.alpha(0.095),
                sep_subtle: Color::WHITE.alpha(0.065),
                art_border: Color::WHITE.alpha(0.10),
                badge_border: Color::WHITE.alpha(0.24),
                text: Color::srgb(0xF5F5F7),
                // Secondary stays a step above tertiary. Tertiary is the quietest
                // label that still clears 4.5:1 on the lightest dark surface.
                text2: Color::WHITE.alpha(0.64),
                text3: Color::WHITE.alpha(0.52),
                control: Color::WHITE.alpha(0.11),
                track: Color::WHITE.alpha(0.16),
                accent,
                accent_text,
                shadow: Color::BLACK.alpha(0.42),
                shadow_soft: Color::BLACK.alpha(0.22),
                green: Color::srgb(0x30D158),
                amber: Color::srgb(0xFFD60A),
                red: Color::srgb(0xFF453A),
                glass: Glass {
                    solid: false,
                    panel: Color::srgba(0x2A2A_2CA8),
                    bar: Color::srgba(0x2626_28D0),
                    button: Color::srgba(0x3030_32B8),
                    opaque: Color::srgb(0x29292B),
                    rim_top: Color::WHITE.alpha(0.17),
                    rim_bottom: Color::WHITE.alpha(0.035),
                    sheen: Color::WHITE.alpha(0.08),
                    contact: Color::BLACK.alpha(0.32),
                    ambient: Color::BLACK.alpha(0.34),
                    saturate: 1.7,
                    brighten: 1.06,
                    sel: Color::WHITE.alpha(0.12),
                    hover: Color::WHITE.alpha(0.07),
                },
            }
        } else {
            Self {
                dark: false,
                hair,
                bg: Color::srgb(0xFFFFFF),
                surface: Color::srgb(0xF5F5F7),
                surface_alt: Color::srgb(0xEBEBF0),
                sidebar_sel: Color::BLACK.alpha(0.085),
                row_alt: Color::BLACK.alpha(0.024),
                hover: Color::BLACK.alpha(0.045),
                press: Color::BLACK.alpha(0.08),
                sep: Color::BLACK.alpha(0.095),
                sep_subtle: Color::BLACK.alpha(0.065),
                art_border: Color::BLACK.alpha(0.09),
                badge_border: Color::BLACK.alpha(0.24),
                text: Color::srgb(0x1D1D1F),
                text2: Color::BLACK.alpha(0.68),
                text3: Color::BLACK.alpha(0.55),
                control: Color::BLACK.alpha(0.075),
                track: Color::BLACK.alpha(0.12),
                accent,
                accent_text,
                shadow: Color::BLACK.alpha(0.16),
                shadow_soft: Color::BLACK.alpha(0.08),
                green: Color::srgb(0x248A3D),
                amber: Color::srgb(0xB25000),
                red: Color::srgb(0xD70015),
                glass: Glass {
                    solid: false,
                    panel: Color::srgba(0xF7F7_F9A6),
                    bar: Color::srgba(0xFBFB_FCD2),
                    button: Color::srgba(0xFFFF_FFC0),
                    opaque: Color::srgb(0xF4F4F6),
                    rim_top: Color::WHITE.alpha(0.95),
                    rim_bottom: Color::BLACK.alpha(0.07),
                    sheen: Color::WHITE.alpha(0.70),
                    contact: Color::BLACK.alpha(0.10),
                    ambient: Color::BLACK.alpha(0.13),
                    saturate: 1.8,
                    brighten: 1.04,
                    sel: Color::BLACK.alpha(0.075),
                    hover: Color::BLACK.alpha(0.045),
                },
            }
        }
    }
}

// ── Typography ───────────────────────────────────────────────────────────────

pub const PAGE_TITLE: TextStyle = TextStyle::new(28.0, 720.0).tracking(-0.55).lh(34.0);
pub const ALBUM_TITLE: TextStyle = TextStyle::new(26.0, 720.0).tracking(-0.45).lh(31.0);
pub const SECTION: TextStyle = TextStyle::new(20.0, 700.0).tracking(-0.3).lh(25.0);
pub const ARTIST_LINK: TextStyle = TextStyle::new(20.0, 480.0).tracking(-0.2).lh(25.0);
pub const H3: TextStyle = TextStyle::new(16.0, 620.0).tracking(-0.15);
pub const BODY: TextStyle = TextStyle::new(13.5, 440.0);
pub const BODY_STRONG: TextStyle = TextStyle::new(13.5, 600.0);
pub const CARD_TITLE: TextStyle = TextStyle::new(13.0, 560.0);
pub const CARD_SUB: TextStyle = TextStyle::new(12.5, 440.0);
pub const SIDEBAR_ITEM: TextStyle = TextStyle::new(13.0, 480.0);
pub const SIDEBAR_ITEM_ON: TextStyle = TextStyle::new(13.0, 600.0);
pub const SIDEBAR_SECTION: TextStyle = TextStyle::new(11.5, 620.0);
pub const SMALL: TextStyle = TextStyle::new(12.0, 450.0);
pub const SMALL_STRONG: TextStyle = TextStyle::new(12.0, 600.0);
pub const TINY: TextStyle = TextStyle::new(10.5, 520.0);
pub const NUM: TextStyle = TextStyle::new(12.0, 460.0).features("'tnum' 1");
pub const NUM_TINY: TextStyle = TextStyle::new(10.5, 500.0).features("'tnum' 1");
pub const LYRIC: TextStyle = TextStyle::new(32.0, 750.0).tracking(-0.5).lh(42.0);
pub const LYRIC_DRAWER: TextStyle = TextStyle::new(18.0, 680.0).tracking(-0.25).lh(24.0);

// ── Motion ───────────────────────────────────────────────────────────────────

/// Hover lift and small control transitions.
pub const SNAP: Spring = Spring::new(0.24, 0.0);
/// Sidebar collapse, drawers and page navigation.
pub const GLIDE: Spring = Spring::new(0.36, 0.0);
/// Shared-element artwork flights into album pages and Now Playing.
pub const FLIGHT: Spring = Spring::new(0.46, 0.06);
/// Slow artwork colour crossfade in full-screen Now Playing.
pub const WASH: Spring = Spring::new(1.2, 0.0);

// ── Artwork palette (used only for full-screen Now Playing & placeholders) ───

/// Colours extracted from a track's artwork for the full-screen Now Playing backdrop.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Palette {
    pub bg: Color,
    pub accent: Color,
    pub secondary: Color,
}

impl Default for Palette {
    fn default() -> Self {
        Palette {
            bg: Color::srgb(0x1E242E),
            accent: Color::srgb(0x3E4E68),
            secondary: Color::srgb(0x2C3644),
        }
    }
}

impl Palette {
    /// From Apple's `bgColor` / `textColor1` / `textColor2` hints.
    pub fn from_artwork(art: Option<&Artwork>) -> Palette {
        let Some(art) = art else {
            return Palette::default();
        };
        let bg = art.bg_color.as_deref().and_then(parse_hex);
        let c1 = art.text_color1.as_deref().and_then(parse_hex);
        let c2 = art.text_color2.as_deref().and_then(parse_hex);
        match (bg, c1, c2) {
            (Some(bg), Some(c1), Some(c2)) => Palette {
                bg,
                accent: c1,
                secondary: c2,
            },
            (Some(bg), Some(c1), None) => Palette::from_pair(bg, c1),
            (Some(bg), None, _) => Palette::from_pair(bg, bg),
            _ => Palette::default(),
        }
    }

    pub fn from_pair(bg: Color, fg: Color) -> Palette {
        let [l, a, b, _] = bg.to_oklab();
        let (c, h) = ((a * a + b * b).sqrt(), b.atan2(a).to_degrees());
        let secondary = oklch(l.clamp(0.28, 0.55), c.clamp(0.04, 0.14), h + 32.0);
        Palette {
            bg,
            accent: fg,
            secondary,
        }
    }

    pub fn from_rgb(dominant: [u8; 3], vivid_rgb: [u8; 3]) -> Palette {
        let bg = Color::srgb_u8(dominant[0], dominant[1], dominant[2]);
        let fg = Color::srgb_u8(vivid_rgb[0], vivid_rgb[1], vivid_rgb[2]);
        Palette::from_pair(bg, fg)
    }

    /// Deep, legibility-safe base colour for full-screen Now Playing so white lyrics stay sharp.
    pub fn fs_base(&self) -> Color {
        let [l, a, b, _] = self.bg.to_oklab();
        let (c, h) = ((a * a + b * b).sqrt(), b.atan2(a).to_degrees());
        oklch(l.clamp(0.14, 0.24), c.clamp(0.02, 0.08), h)
    }
}

/// Exact artwork `bg_color` if provided, else a neutral placeholder surface for the current theme.
pub fn placeholder_bg(art: Option<&Artwork>, t: Theme) -> Color {
    art.and_then(|a| a.bg_color.as_deref())
        .and_then(parse_hex)
        .unwrap_or(t.surface)
}

pub fn parse_hex(s: &str) -> Option<Color> {
    let s = s.trim_start_matches('#');
    if s.len() != 6 {
        return None;
    }
    u32::from_str_radix(s, 16).ok().map(Color::srgb)
}

pub fn fmt_time(ms: u64) -> String {
    let s = ms / 1000;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, (s / 60) % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

pub fn fmt_total(ms: u64) -> String {
    let min = (ms / 60_000).max(1);
    if min >= 60 {
        format!("{} hr {} min", min / 60, min % 60)
    } else {
        format!("{min} minutes")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accent_text_is_readable_in_both_appearances() {
        for (color, name) in Accent::OPTIONS {
            for dark in [true, false] {
                let t = Theme::resolve(dark, 1.0, color);
                assert!(
                    contrast(t.accent_text, t.surface) >= 4.5,
                    "{name} dark={dark}"
                );
                assert!(contrast(Color::WHITE, t.accent) >= 3.0, "{name}");
            }
        }
    }

    #[test]
    fn dark_and_light_themes_are_neutral_and_high_contrast() {
        let dark = Theme::resolve(true, 1.0, Accent::Red);
        let light = Theme::resolve(false, 2.0, Accent::Red);
        assert!(dark.bg.luminance() < 0.05);
        assert!(dark.text.luminance() > 0.8);
        assert!(light.bg.luminance() > 0.95);
        assert!(light.text.luminance() < 0.05);
        assert!((light.hair - 0.5).abs() < 1e-4);
        assert!(
            contrast(dark.text3, dark.glass.opaque) >= 4.5,
            "dark tertiary {}",
            contrast(dark.text3, dark.glass.opaque)
        );
        assert!(
            contrast(dark.text3, dark.surface) >= 4.5,
            "dark tertiary on surface"
        );
        assert!(
            contrast(light.text3, Color::WHITE) >= 4.5,
            "light tertiary {}",
            contrast(light.text3, Color::WHITE)
        );
        assert!(
            contrast(light.text3, light.surface_alt) >= 4.5,
            "light tertiary on alt"
        );
        assert!(contrast(dark.text2, dark.glass.opaque) > contrast(dark.text3, dark.glass.opaque));
        assert!(contrast(light.text2, Color::WHITE) > contrast(light.text3, Color::WHITE));
    }

    /// WCAG contrast of `fg` drawn with straight alpha over an opaque `bg`, blended in sRGB
    /// the way a painted pixel is measured.
    fn contrast(fg: Color, bg: Color) -> f32 {
        fn enc(c: f32) -> f32 {
            if c <= 0.0031308 {
                12.92 * c
            } else {
                1.055 * c.powf(1.0 / 2.4) - 0.055
            }
        }
        fn dec(c: f32) -> f32 {
            if c <= 0.04045 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        }
        let mix = |f: f32, b: f32| dec(enc(f) * fg.a + enc(b) * (1.0 - fg.a));
        let painted = Color {
            r: mix(fg.r, bg.r),
            g: mix(fg.g, bg.g),
            b: mix(fg.b, bg.b),
            a: 1.0,
        };
        let (hi, lo) = {
            let (a, b) = (painted.luminance(), bg.luminance());
            if a > b { (a, b) } else { (b, a) }
        };
        (hi + 0.05) / (lo + 0.05)
    }
}
