//! Built-in curated theme palettes and user JSON themes loaded from `~/.config/lyra/themes/*.json`.

use std::collections::HashSet;
use std::fmt;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use rune::Color;
use serde::de::{self, Deserializer, Visitor};
use serde::{Deserialize, Serialize};

use crate::theme::{self, oklch_gamut, to_oklch};

const RGB_MASK: u32 = 0x00FF_FFFF;

/// Maximum number of user JSON themes loaded from disk.
pub const MAX_USER_THEMES: usize = 64;

/// Maximum allowed size of a single user theme JSON file (64 KiB).
pub const MAX_THEME_FILE_BYTES: u64 = 64 * 1024;

/// A resolved theme palette, either built into Lyra or loaded from a user JSON file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CustomTheme {
    pub id: String,
    pub name: String,
    pub dark: bool,
    pub bg: u32,
    pub surface: u32,
    pub surface_alt: u32,
    pub text: u32,
    pub text2: Option<u32>,
    pub text3: Option<u32>,
    pub default_accent: Option<u32>,
    pub glass_panel: Option<u32>,
    pub glass_bar: Option<u32>,
    pub green: Option<u32>,
    pub amber: Option<u32>,
    pub red: Option<u32>,
    pub builtin: bool,
    pub path: Option<PathBuf>,
}

/// JSON schema for `~/.config/lyra/themes/*.json`.
///
/// Colors accept `#RRGGBB`, `RRGGBB`, `#RGB`, `RGB`, or a numeric `0xRRGGBB` value.
/// Any omitted field falls back to harmonious defaults derived from `bg` and `dark`.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ThemePalette {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub dark: Option<bool>,
    #[serde(default, deserialize_with = "de_opt_rgb")]
    pub bg: Option<u32>,
    #[serde(default, deserialize_with = "de_opt_rgb")]
    pub surface: Option<u32>,
    #[serde(default, deserialize_with = "de_opt_rgb")]
    pub surface_alt: Option<u32>,
    #[serde(default, deserialize_with = "de_opt_rgb")]
    pub text: Option<u32>,
    #[serde(default, deserialize_with = "de_opt_rgb")]
    pub text2: Option<u32>,
    #[serde(default, deserialize_with = "de_opt_rgb")]
    pub text3: Option<u32>,
    #[serde(default, deserialize_with = "de_opt_rgb")]
    pub default_accent: Option<u32>,
    #[serde(default, deserialize_with = "de_opt_rgb")]
    pub glass_panel: Option<u32>,
    #[serde(default, deserialize_with = "de_opt_rgb")]
    pub glass_bar: Option<u32>,
    #[serde(default, deserialize_with = "de_opt_rgb")]
    pub green: Option<u32>,
    #[serde(default, deserialize_with = "de_opt_rgb")]
    pub amber: Option<u32>,
    #[serde(default, deserialize_with = "de_opt_rgb")]
    pub red: Option<u32>,
}

impl ThemePalette {
    fn into_custom_theme(self, id: String, fallback_name: String, path: PathBuf) -> CustomTheme {
        let dark = self.dark.unwrap_or_else(|| {
            self.bg
                .map(|rgb| Color::srgb(rgb & RGB_MASK).luminance() < 0.35)
                .unwrap_or(true)
        });
        let bg = self
            .bg
            .map(|v| v & RGB_MASK)
            .unwrap_or(if dark { 0x1E1E1E } else { 0xFFFFFF });
        let surface = self.surface.map(|v| v & RGB_MASK).unwrap_or_else(|| {
            if self.bg.is_some() {
                derive_surface_from_bg(bg, dark, false)
            } else if dark {
                0x272729
            } else {
                0xF5F5F7
            }
        });
        let surface_alt = self.surface_alt.map(|v| v & RGB_MASK).unwrap_or_else(|| {
            if self.bg.is_some() {
                derive_surface_from_bg(bg, dark, true)
            } else if dark {
                0x1C1C1E
            } else {
                0xEBEBF0
            }
        });
        let text =
            self.text
                .map(|v| v & RGB_MASK)
                .unwrap_or(if dark { 0xF5F5F7 } else { 0x1D1D1F });
        let name = self
            .name
            .as_deref()
            .map(sanitize_display_name)
            .filter(|n| !n.is_empty())
            .unwrap_or(fallback_name);

        CustomTheme {
            id,
            name,
            dark,
            bg,
            surface,
            surface_alt,
            text,
            text2: self.text2.map(|v| v & RGB_MASK),
            text3: self.text3.map(|v| v & RGB_MASK),
            default_accent: self.default_accent.map(|v| v & RGB_MASK),
            glass_panel: self.glass_panel.map(|v| v & RGB_MASK),
            glass_bar: self.glass_bar.map(|v| v & RGB_MASK),
            green: self.green.map(|v| v & RGB_MASK),
            amber: self.amber.map(|v| v & RGB_MASK),
            red: self.red.map(|v| v & RGB_MASK),
            builtin: false,
            path: Some(path),
        }
    }
}

fn de_opt_rgb<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<u32>, D::Error> {
    struct OptRgbVisitor;

    impl<'de> Visitor<'de> for OptRgbVisitor {
        type Value = Option<u32>;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a hex color string like #RRGGBB, a 24-bit integer, or null")
        }

        fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
            Ok(None)
        }

        fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
            Ok(None)
        }

        fn visit_some<D2: Deserializer<'de>>(self, d: D2) -> Result<Self::Value, D2::Error> {
            d.deserialize_any(RgbVisitor).map(Some)
        }

        fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
            RgbVisitor.visit_str(v).map(Some)
        }

        fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> {
            RgbVisitor.visit_u64(v).map(Some)
        }
    }

    struct RgbVisitor;

    impl<'de> Visitor<'de> for RgbVisitor {
        type Value = u32;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a hex color string like #RRGGBB or a 24-bit integer")
        }

        fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
            theme::parse_accent_hex(v).ok_or_else(|| E::custom(format!("invalid hex color '{v}'")))
        }

        fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> {
            if v <= u32::MAX as u64 {
                Ok(v as u32 & RGB_MASK)
            } else {
                Err(E::custom(format!("color value out of range: {v}")))
            }
        }
    }

    deserializer.deserialize_option(OptRgbVisitor)
}

fn derive_surface_from_bg(bg: u32, dark: bool, recessed: bool) -> u32 {
    let [l, c, h] = to_oklch(Color::srgb(bg & RGB_MASK));
    let next_l = if dark {
        if recessed {
            (l - 0.03).clamp(0.04, 0.30)
        } else {
            (l + 0.055).clamp(0.15, 0.38)
        }
    } else if recessed {
        (l - 0.065).clamp(0.78, 0.94)
    } else {
        (l - 0.03).clamp(0.84, 0.97)
    };
    color_to_rgb24(oklch_gamut(next_l, c * 0.9, h))
}

fn color_to_rgb24(c: Color) -> u32 {
    fn to_u8(lin: f32) -> u8 {
        let lin = lin.clamp(0.0, 1.0);
        let s = if lin <= 0.003_130_8 {
            12.92 * lin
        } else {
            1.055 * lin.powf(1.0 / 2.4) - 0.055
        };
        (s.clamp(0.0, 1.0) * 255.0).round() as u8
    }
    ((to_u8(c.r) as u32) << 16) | ((to_u8(c.g) as u32) << 8) | (to_u8(c.b) as u32)
}

/// Curated built-in theme palettes (in addition to `Default` System / Light / Dark).
pub fn builtin_themes() -> Vec<CustomTheme> {
    vec![
        CustomTheme {
            id: "midnight".into(),
            name: "Midnight".into(),
            dark: true,
            bg: 0x0B0B0D,
            surface: 0x141418,
            surface_alt: 0x070709,
            text: 0xF5F5F7,
            text2: None,
            text3: None,
            default_accent: None,
            glass_panel: Some(0x15151A),
            glass_bar: Some(0x111115),
            green: None,
            amber: None,
            red: None,
            builtin: true,
            path: None,
        },
        CustomTheme {
            id: "nord".into(),
            name: "Nord".into(),
            dark: true,
            bg: 0x2E3440,
            surface: 0x3B4252,
            surface_alt: 0x272C36,
            text: 0xECEFF4,
            text2: Some(0xD8DEE9),
            text3: Some(0xA7B2C6),
            default_accent: Some(0x88C0D0),
            glass_panel: Some(0x363D4C),
            glass_bar: Some(0x303644),
            green: Some(0xA3BE8C),
            amber: Some(0xEBCB8B),
            red: Some(0xBF616A),
            builtin: true,
            path: None,
        },
        CustomTheme {
            id: "catppuccin-mocha".into(),
            name: "Catppuccin Mocha".into(),
            dark: true,
            bg: 0x1E1E2E,
            surface: 0x313244,
            surface_alt: 0x181825,
            text: 0xCDD6F4,
            text2: Some(0xBAC2DE),
            text3: Some(0xA6ADC8),
            default_accent: Some(0xCBA6F7),
            glass_panel: Some(0x2B2C3D),
            glass_bar: Some(0x242436),
            green: Some(0xA6E3A1),
            amber: Some(0xF9E2AF),
            red: Some(0xF38BA8),
            builtin: true,
            path: None,
        },
        CustomTheme {
            id: "catppuccin-latte".into(),
            name: "Catppuccin Latte".into(),
            dark: false,
            bg: 0xEFF1F5,
            surface: 0xE6E9EF,
            surface_alt: 0xDCE0E8,
            text: 0x4C4F69,
            text2: Some(0x5C5F77),
            text3: Some(0x63677F),
            default_accent: Some(0x8839EF),
            glass_panel: Some(0xECEFF4),
            glass_bar: Some(0xF2F4F8),
            green: Some(0x40A02B),
            amber: Some(0xDF8E1D),
            red: Some(0xD20F39),
            builtin: true,
            path: None,
        },
        CustomTheme {
            id: "rose-pine".into(),
            name: "Rosé Pine".into(),
            dark: true,
            bg: 0x191724,
            surface: 0x1F1D2E,
            surface_alt: 0x14121E,
            text: 0xE0DEF4,
            text2: Some(0xB4B0CC),
            text3: Some(0x9A95B5),
            default_accent: Some(0xEBBCBA),
            glass_panel: Some(0x232034),
            glass_bar: Some(0x1D1A2B),
            green: Some(0x9CCFD8),
            amber: Some(0xF6C177),
            red: Some(0xEB6F92),
            builtin: true,
            path: None,
        },
        CustomTheme {
            id: "gruvbox-dark".into(),
            name: "Gruvbox Dark".into(),
            dark: true,
            bg: 0x282828,
            surface: 0x3C3836,
            surface_alt: 0x1D2021,
            text: 0xEBDBB2,
            text2: Some(0xD5C4A1),
            text3: Some(0xBDAE93),
            default_accent: Some(0xFE8019),
            glass_panel: Some(0x35312F),
            glass_bar: Some(0x2E2B2A),
            green: Some(0xB8BB26),
            amber: Some(0xFABD2F),
            red: Some(0xFB4934),
            builtin: true,
            path: None,
        },
        CustomTheme {
            id: "solarized-dark".into(),
            name: "Solarized Dark".into(),
            dark: true,
            bg: 0x002B36,
            surface: 0x073642,
            surface_alt: 0x00212B,
            text: 0xEEE8D5,
            text2: Some(0xB5C1C1),
            text3: Some(0x93A1A1),
            default_accent: Some(0x268BD2),
            glass_panel: Some(0x0A3B47),
            glass_bar: Some(0x05313C),
            green: Some(0x859900),
            amber: Some(0xB58900),
            red: Some(0xDC322F),
            builtin: true,
            path: None,
        },
    ]
}

/// Directory storing user-authored JSON themes (`~/.config/lyra/themes`).
pub fn themes_dir() -> Option<PathBuf> {
    dirs::config_dir().map(|d| d.join("lyra").join("themes"))
}

/// Loads all built-in palettes followed by user themes from [`themes_dir`] (skipped in headless
/// snapshot runs and unit tests for deterministic environments).
pub fn load_all_themes() -> Vec<CustomTheme> {
    if cfg!(test) || rune::is_headless() {
        return builtin_themes();
    }
    load_all_themes_in(themes_dir().as_deref())
}

/// Loads all built-in palettes plus any valid user JSON themes in `dir`.
pub fn load_all_themes_in(dir: Option<&Path>) -> Vec<CustomTheme> {
    let mut all = builtin_themes();
    if let Some(dir) = dir {
        all.extend(load_user_themes(dir));
    }
    all
}

/// Computes the initial window [`rune::ColorScheme`] from saved preferences, honoring a saved
/// custom theme's dark/light polarity when present.
pub fn initial_color_scheme(saved: &crate::app::Saved) -> rune::ColorScheme {
    let Some(id) = saved.custom_theme.as_deref() else {
        return saved.appearance.to_color_scheme();
    };
    let themes = load_all_themes();
    match themes.iter().find(|t| t.id == id) {
        Some(palette) if palette.dark => rune::ColorScheme::Dark,
        Some(_) => rune::ColorScheme::Light,
        None => saved.appearance.to_color_scheme(),
    }
}

/// Loads up to [`MAX_USER_THEMES`] valid `.json` theme files from `dir`.
///
/// Oversized (> [`MAX_THEME_FILE_BYTES`]) or malformed files are logged and skipped without
/// panicking.
pub fn load_user_themes(dir: &Path) -> Vec<CustomTheme> {
    let entries = match fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Vec::new(),
        Err(e) => {
            log::warn!("themes: couldn't read {}: {e}", dir.display());
            return Vec::new();
        }
    };

    let mut json_paths: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|path| {
            path.extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
        })
        .collect();
    json_paths.sort_by(|a, b| {
        let ka = a
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        let kb = b
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        ka.cmp(&kb).then_with(|| a.cmp(b))
    });

    let mut used_ids = HashSet::new();
    let mut loaded = Vec::new();
    for path in json_paths {
        if loaded.len() >= MAX_USER_THEMES {
            log::warn!(
                "themes: reached limit of {MAX_USER_THEMES} user themes in {}",
                dir.display()
            );
            break;
        }
        let meta = match fs::metadata(&path) {
            Ok(m) => m,
            Err(e) => {
                log::warn!("themes: skipping {}: {e}", path.display());
                continue;
            }
        };
        if !meta.is_file() {
            continue;
        }
        if meta.len() > MAX_THEME_FILE_BYTES {
            log::warn!(
                "themes: skipping {} ({} bytes exceeds {MAX_THEME_FILE_BYTES} byte limit)",
                path.display(),
                meta.len()
            );
            continue;
        }
        let bytes = match read_bounded(&path, MAX_THEME_FILE_BYTES) {
            Ok(Some(bytes)) => bytes,
            Ok(None) => {
                log::warn!(
                    "themes: skipping {} (exceeds {MAX_THEME_FILE_BYTES} byte limit)",
                    path.display()
                );
                continue;
            }
            Err(e) => {
                log::warn!("themes: couldn't read {}: {e}", path.display());
                continue;
            }
        };
        let palette: ThemePalette = match serde_json::from_slice(&bytes) {
            Ok(p) => p,
            Err(e) => {
                log::warn!("themes: ignoring malformed {}: {e}", path.display());
                continue;
            }
        };
        let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("theme");
        let base_slug = sanitize_theme_slug(stem);
        let id = unique_user_id(&base_slug, &mut used_ids);
        let fallback_name = title_case_stem(stem);
        loaded.push(palette.into_custom_theme(id, fallback_name, path));
    }
    loaded
}

fn read_bounded(path: &Path, limit: u64) -> io::Result<Option<Vec<u8>>> {
    let file = fs::File::open(path)?;
    let mut buf = Vec::new();
    file.take(limit + 1).read_to_end(&mut buf)?;
    if buf.len() as u64 > limit {
        return Ok(None);
    }
    Ok(Some(buf))
}

fn sanitize_theme_slug(stem: &str) -> String {
    let mut out = String::with_capacity(stem.len().min(48));
    let mut prev_dash = false;
    for ch in stem.chars() {
        if out.len() >= 48 {
            break;
        }
        if ch.is_ascii_alphanumeric() || ch == '_' {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() { "theme".into() } else { out }
}

fn unique_user_id(base_slug: &str, used: &mut HashSet<String>) -> String {
    let first = format!("user:{base_slug}");
    if used.insert(first.clone()) {
        return first;
    }
    for n in 2..=MAX_USER_THEMES + 2 {
        let candidate = format!("user:{base_slug}-{n}");
        if used.insert(candidate.clone()) {
            return candidate;
        }
    }
    first
}

fn sanitize_display_name(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(40)
        .collect();
    cleaned.trim().to_string()
}

fn title_case_stem(stem: &str) -> String {
    let mut out = String::new();
    for part in stem
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|p| !p.is_empty())
    {
        if !out.is_empty() {
            out.push(' ');
        }
        let mut chars = part.chars();
        if let Some(first) = chars.next() {
            out.push(first.to_ascii_uppercase());
            for ch in chars {
                out.push(ch.to_ascii_lowercase());
            }
        }
    }
    if out.is_empty() {
        "Custom Theme".into()
    } else {
        sanitize_display_name(&out)
    }
}

const SAMPLE_THEME_JSON: &str = r##"{
  "_note": "Custom Lyra theme. Edit any #RRGGBB or #RGB hex color, then click Reload in Settings -> Appearance. Optional fields may be omitted.",
  "name": "My Theme",
  "dark": true,
  "bg": "#141824",
  "surface": "#1D2333",
  "surface_alt": "#0F131D",
  "text": "#EDF2FF",
  "text2": "#B8C4E0",
  "text3": "#8E9BB8",
  "default_accent": "#5E9EFF",
  "glass_panel": "#1B2130",
  "glass_bar": "#161B28",
  "green": "#4ADE80",
  "amber": "#FBBF24",
  "red": "#F87171"
}
"##;

/// Atomically writes a documented starter theme (`my-theme.json`, or `my-theme-N.json` if one
/// already exists) into `dir` with private permissions (`0700` dir, `0600` file on Unix).
pub fn write_sample_theme(dir: &Path) -> io::Result<PathBuf> {
    crate::account::ensure_private_dir(dir)?;
    let target = next_sample_path(dir);
    atomic_write_private(dir, &target, SAMPLE_THEME_JSON.as_bytes())?;
    Ok(target)
}

fn next_sample_path(dir: &Path) -> PathBuf {
    let first = dir.join("my-theme.json");
    if !first.exists() {
        return first;
    }
    for n in 2..=99 {
        let candidate = dir.join(format!("my-theme-{n}.json"));
        if !candidate.exists() {
            return candidate;
        }
    }
    first
}

fn atomic_write_private(dir: &Path, target: &Path, bytes: &[u8]) -> io::Result<()> {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let pid = std::process::id();
    let mut tmp_path = None;
    let res = (|| -> io::Result<()> {
        let mut opened = None;
        for _ in 0..64 {
            let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
            let candidate = dir.join(format!(".theme.{pid}.{seq}.tmp"));
            let mut opts = fs::OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            match opts.open(&candidate) {
                Ok(file) => {
                    opened = Some((candidate, file));
                    break;
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        let (tmp, mut file) = opened.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::AlreadyExists,
                "could not allocate unique temp file",
            )
        })?;
        tmp_path = Some(tmp.clone());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(fs::Permissions::from_mode(0o600))?;
        }
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, target)?;
        Ok(())
    })();
    if res.is_err()
        && let Some(tmp) = tmp_path
    {
        let _ = fs::remove_file(&tmp);
    }
    res
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::{Accent, Theme, contrast_ratio};

    #[test]
    fn builtin_themes_resolve_with_accessible_contrast() {
        let themes = builtin_themes();
        assert!(themes.len() >= 6);
        let mut ids = HashSet::new();
        let test_accents = [
            Accent::Red,
            Accent::Blue,
            Accent::Green,
            Accent::Custom(0x000000),
            Accent::Custom(0xFFFFFF),
            Accent::Custom(0xFFFF00),
            Accent::Custom(0x00FFFF),
            Accent::Custom(0xFF2D55),
        ];
        for palette in &themes {
            assert!(
                ids.insert(palette.id.clone()),
                "duplicate id {}",
                palette.id
            );
            assert!(palette.builtin);
            assert!(palette.path.is_none());
            for accent in test_accents {
                let t = Theme::resolve_custom(palette, 1.0, accent);
                assert_eq!(t.dark, palette.dark);
                assert!(
                    contrast_ratio(t.text, t.bg) >= 4.5,
                    "{} text vs bg: {:.2}",
                    palette.id,
                    contrast_ratio(t.text, t.bg)
                );
                assert!(
                    contrast_ratio(t.text, t.surface) >= 4.5,
                    "{} text vs surface: {:.2}",
                    palette.id,
                    contrast_ratio(t.text, t.surface)
                );
                assert!(
                    contrast_ratio(t.text2, t.bg) >= 4.5,
                    "{} text2 vs bg: {:.2}",
                    palette.id,
                    contrast_ratio(t.text2, t.bg)
                );
                assert!(
                    contrast_ratio(t.text3, t.surface) >= 4.5,
                    "{} text3 vs surface: {:.2}",
                    palette.id,
                    contrast_ratio(t.text3, t.surface)
                );
                assert!(
                    contrast_ratio(t.accent_text, t.bg) >= 4.5,
                    "{} accent {accent:?} vs bg: {:.2}",
                    palette.id,
                    contrast_ratio(t.accent_text, t.bg)
                );
                assert!(
                    contrast_ratio(t.accent_text, t.surface) >= 4.5,
                    "{} accent {accent:?} vs surface: {:.2}",
                    palette.id,
                    contrast_ratio(t.accent_text, t.surface)
                );
                if matches!(accent, Accent::Custom(_)) {
                    assert!(
                        contrast_ratio(Color::WHITE, t.accent) >= 4.5,
                        "{} custom accent {accent:?} fill contrast: {:.2}",
                        palette.id,
                        contrast_ratio(Color::WHITE, t.accent)
                    );
                }
                let solid = t.solid_chrome();
                assert!(solid.glass.solid);
                assert!((solid.glass.opaque.a - 1.0).abs() < 1e-4);
            }
        }
    }

    #[test]
    fn disk_loader_handles_valid_partial_malformed_and_oversized_files() {
        let dir = tempfile::tempdir().unwrap();

        // 1. Complete valid theme
        fs::write(
            dir.path().join("Ocean Breeze.json"),
            r##"{
                "name": "Ocean Breeze",
                "dark": true,
                "bg": "#0F172A",
                "surface": "#1E293B",
                "surface_alt": "#091020",
                "text": "#F1F5F9",
                "default_accent": "#38BDF8"
            }"##,
        )
        .unwrap();

        // 2. Partial theme (only bg provided — should infer dark, derive surface/text/name)
        fs::write(
            dir.path().join("minimal-light.json"),
            r##"{"bg": "#FAF7F2"}"##,
        )
        .unwrap();

        // 3. Malformed JSON syntax
        fs::write(dir.path().join("broken.json"), "{ not valid json").unwrap();

        // 4. Invalid hex value
        fs::write(
            dir.path().join("bad-hex.json"),
            r##"{"name": "Bad", "bg": "#zzzzzz"}"##,
        )
        .unwrap();

        // 5. Oversized file (> 64 KiB)
        let big = format!(
            r##"{{"name":"Huge","bg":"#111111","pad":"{}"}}"##,
            "a".repeat(70_000)
        );
        fs::write(dir.path().join("huge.json"), big).unwrap();

        // 6. Non-json file (ignored)
        fs::write(dir.path().join("notes.txt"), "hello").unwrap();

        let themes = load_user_themes(dir.path());
        assert_eq!(themes.len(), 2);

        let minimal = themes
            .iter()
            .find(|t| t.id == "user:minimal-light")
            .expect("partial theme loaded");
        assert!(!minimal.dark, "light bg should infer dark=false");
        assert_eq!(minimal.name, "Minimal Light");
        assert_eq!(minimal.bg, 0xFAF7F2);
        let resolved_minimal = Theme::resolve_custom(minimal, 1.0, Accent::Red);
        assert!(contrast_ratio(resolved_minimal.text, resolved_minimal.bg) >= 4.5);
        assert!(contrast_ratio(resolved_minimal.accent_text, resolved_minimal.bg) >= 4.5);

        let ocean = themes
            .iter()
            .find(|t| t.id == "user:ocean-breeze")
            .expect("ocean theme loaded");
        assert!(ocean.dark);
        assert!(!ocean.builtin);
        assert_eq!(ocean.name, "Ocean Breeze");
        assert_eq!(ocean.default_accent, Some(0x38BDF8));
        assert!(ocean.path.is_some());
    }

    #[test]
    fn write_sample_theme_creates_valid_loadable_theme_without_clobbering() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("themes");

        let first = write_sample_theme(&dir).unwrap();
        assert_eq!(first, dir.join("my-theme.json"));
        assert!(first.exists());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let dir_mode = fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
            let file_mode = fs::metadata(&first).unwrap().permissions().mode() & 0o777;
            assert_eq!(dir_mode, 0o700);
            assert_eq!(file_mode, 0o600);
        }

        let loaded = load_user_themes(&dir);
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].id, "user:my-theme");
        assert_eq!(loaded[0].name, "My Theme");
        let t = Theme::resolve_custom(&loaded[0], 1.0, Accent::Custom(0x5E9EFF));
        assert!(contrast_ratio(t.text, t.bg) >= 4.5);
        assert!(contrast_ratio(t.text3, t.surface) >= 4.5);
        assert!(contrast_ratio(t.accent_text, t.bg) >= 4.5);

        // Second call allocates my-theme-2.json instead of overwriting user edits.
        let second = write_sample_theme(&dir).unwrap();
        assert_eq!(second, dir.join("my-theme-2.json"));
        assert_eq!(load_user_themes(&dir).len(), 2);
    }

    #[test]
    fn disk_loader_enforces_theme_count_cap() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..(MAX_USER_THEMES + 6) {
            fs::write(
                dir.path().join(format!("t-{i:03}.json")),
                format!(r##"{{"name":"Theme {i}","bg":"#141824"}}"##),
            )
            .unwrap();
        }
        let loaded = load_user_themes(dir.path());
        assert_eq!(loaded.len(), MAX_USER_THEMES);
    }
}
