//! Rule-based Smart Playlists: data model, pure track evaluator, starter presets,
//! and atomic owner-only JSON persistence (`~/.config/lyra/smart-playlists.json`).

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};

use lyra_core::Track;
use serde::{Deserialize, Serialize};

const FILE_NAME: &str = "smart-playlists.json";
const SECS_PER_DAY: u64 = 86_400;

/// Whether a track must satisfy every rule (`All`) or at least one (`Any`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MatchMode {
    #[default]
    All,
    Any,
}

impl MatchMode {
    pub const fn label(self) -> &'static str {
        match self {
            Self::All => "All rules",
            Self::Any => "Any rule",
        }
    }

    pub const fn summary_prefix(self) -> &'static str {
        match self {
            Self::All => "All of",
            Self::Any => "Any of",
        }
    }
}

/// A track attribute that a [`SmartRule`] can inspect.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RuleField {
    #[default]
    Title,
    Artist,
    Album,
    Genre,
    ReleaseYear,
    DurationSecs,
    DateAddedDays,
    PlayCount,
    Favorite,
    Explicit,
    Lossless,
    HiResLossless,
    DolbyAtmos,
}

impl RuleField {
    pub const ALL: [RuleField; 13] = [
        Self::Title,
        Self::Artist,
        Self::Album,
        Self::Genre,
        Self::ReleaseYear,
        Self::DurationSecs,
        Self::DateAddedDays,
        Self::PlayCount,
        Self::Favorite,
        Self::Explicit,
        Self::Lossless,
        Self::HiResLossless,
        Self::DolbyAtmos,
    ];

    pub const fn id(self) -> &'static str {
        match self {
            Self::Title => "title",
            Self::Artist => "artist",
            Self::Album => "album",
            Self::Genre => "genre",
            Self::ReleaseYear => "release-year",
            Self::DurationSecs => "duration-secs",
            Self::DateAddedDays => "date-added-days",
            Self::PlayCount => "play-count",
            Self::Favorite => "favorite",
            Self::Explicit => "explicit",
            Self::Lossless => "lossless",
            Self::HiResLossless => "hi-res-lossless",
            Self::DolbyAtmos => "dolby-atmos",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Title => "Title",
            Self::Artist => "Artist",
            Self::Album => "Album",
            Self::Genre => "Genre",
            Self::ReleaseYear => "Release Year",
            Self::DurationSecs => "Duration (sec)",
            Self::DateAddedDays => "Date Added (days)",
            Self::PlayCount => "Play Count",
            Self::Favorite => "Favorite",
            Self::Explicit => "Explicit",
            Self::Lossless => "Lossless",
            Self::HiResLossless => "Hi-Res Lossless",
            Self::DolbyAtmos => "Dolby Atmos",
        }
    }

    pub const fn short_label(self) -> &'static str {
        match self {
            Self::DurationSecs => "Duration",
            Self::DateAddedDays => "Date Added",
            other => other.label(),
        }
    }

    /// Operators valid for this field, used by the rule-builder UI.
    pub const fn valid_ops(self) -> &'static [RuleOp] {
        match self {
            Self::Title | Self::Artist | Self::Album | Self::Genre => &[
                RuleOp::Contains,
                RuleOp::NotContains,
                RuleOp::Equals,
                RuleOp::NotEquals,
            ],
            Self::DateAddedDays => &[
                RuleOp::WithinDays,
                RuleOp::OlderThanDays,
                RuleOp::LessThan,
                RuleOp::GreaterThan,
                RuleOp::Equals,
            ],
            Self::ReleaseYear | Self::DurationSecs | Self::PlayCount => {
                &[RuleOp::GreaterThan, RuleOp::LessThan, RuleOp::Equals]
            }
            Self::Favorite
            | Self::Explicit
            | Self::Lossless
            | Self::HiResLossless
            | Self::DolbyAtmos => &[RuleOp::IsTrue, RuleOp::IsFalse],
        }
    }

    /// Sensible initial operator when the user switches a rule to this field.
    pub const fn default_op(self) -> RuleOp {
        match self {
            Self::Title | Self::Artist | Self::Album | Self::Genre => RuleOp::Contains,
            Self::DateAddedDays => RuleOp::WithinDays,
            Self::ReleaseYear | Self::DurationSecs | Self::PlayCount => RuleOp::GreaterThan,
            Self::Favorite
            | Self::Explicit
            | Self::Lossless
            | Self::HiResLossless
            | Self::DolbyAtmos => RuleOp::IsTrue,
        }
    }

    pub const fn is_boolean(self) -> bool {
        matches!(
            self,
            Self::Favorite
                | Self::Explicit
                | Self::Lossless
                | Self::HiResLossless
                | Self::DolbyAtmos
        )
    }

    pub const fn value_placeholder(self) -> &'static str {
        match self {
            Self::Title => "e.g. Midnight",
            Self::Artist => "e.g. Neon Tides",
            Self::Album => "e.g. Glass Gardens",
            Self::Genre => "e.g. Electronic",
            Self::ReleaseYear => "e.g. 2024",
            Self::DurationSecs => "e.g. 180",
            Self::DateAddedDays => "e.g. 30",
            Self::PlayCount => "e.g. 5",
            Self::Favorite
            | Self::Explicit
            | Self::Lossless
            | Self::HiResLossless
            | Self::DolbyAtmos => "",
        }
    }
}

/// Comparison operator for a [`SmartRule`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RuleOp {
    #[default]
    Contains,
    NotContains,
    Equals,
    NotEquals,
    GreaterThan,
    LessThan,
    WithinDays,
    OlderThanDays,
    IsTrue,
    IsFalse,
}

impl RuleOp {
    pub const fn id(self) -> &'static str {
        match self {
            Self::Contains => "contains",
            Self::NotContains => "not-contains",
            Self::Equals => "equals",
            Self::NotEquals => "not-equals",
            Self::GreaterThan => "greater-than",
            Self::LessThan => "less-than",
            Self::WithinDays => "within-days",
            Self::OlderThanDays => "older-than-days",
            Self::IsTrue => "is-true",
            Self::IsFalse => "is-false",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Contains => "contains",
            Self::NotContains => "does not contain",
            Self::Equals => "equals",
            Self::NotEquals => "does not equal",
            Self::GreaterThan => "greater than",
            Self::LessThan => "less than",
            Self::WithinDays => "within days",
            Self::OlderThanDays => "older than days",
            Self::IsTrue => "is true",
            Self::IsFalse => "is false",
        }
    }

    pub const fn needs_value(self) -> bool {
        !matches!(self, Self::IsTrue | Self::IsFalse)
    }
}

/// One predicate inside a [`SmartPlaylist`].
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SmartRule {
    pub field: RuleField,
    pub op: RuleOp,
    #[serde(default)]
    pub value: String,
}

impl SmartRule {
    pub fn new(field: RuleField, op: RuleOp, value: impl Into<String>) -> Self {
        Self {
            field,
            op,
            value: value.into(),
        }
    }

    /// Validates this rule's value before saving a Smart Playlist.
    /// Rejects blank text values and invalid numeric/duration values instead of silently
    /// matching everything or nothing.
    pub fn validate(&self) -> Option<String> {
        let v = self.value.trim();
        match self.field {
            RuleField::Title | RuleField::Artist | RuleField::Album | RuleField::Genre => {
                if self.op.needs_value() && v.is_empty() {
                    return Some(format!("Enter a value for {}.", self.field.label()));
                }
            }
            RuleField::ReleaseYear => {
                let valid = parse_u64(v).is_some_and(|y| (1000..=2999).contains(&y));
                if !valid {
                    return Some("Release Year must be a 4-digit year (e.g. 2024).".into());
                }
            }
            RuleField::DurationSecs => {
                if parse_duration_secs(v).is_none() {
                    return Some(
                        "Duration must be a number of seconds or M:SS (e.g. 180 or 3:00).".into(),
                    );
                }
            }
            RuleField::DateAddedDays => {
                if parse_u64(v).is_none() {
                    return Some("Date Added must be a whole number of days (e.g. 30).".into());
                }
            }
            RuleField::PlayCount => {
                if parse_u64(v).is_none() {
                    return Some("Play Count must be a whole number (e.g. 5).".into());
                }
            }
            RuleField::Favorite
            | RuleField::Explicit
            | RuleField::Lossless
            | RuleField::HiResLossless
            | RuleField::DolbyAtmos => {
                if self.op.needs_value() && parse_bool(v).is_none() {
                    return Some(format!(
                        "{} value must be true or false.",
                        self.field.label()
                    ));
                }
            }
        }
        None
    }

    pub fn matches(&self, track: &Track, ctx: &EvalContext<'_>) -> bool {
        match self.field {
            RuleField::Title => eval_text(&track.title, self.op, &self.value),
            RuleField::Artist => eval_text(&track.artist, self.op, &self.value),
            RuleField::Album => eval_text(&track.album, self.op, &self.value),
            RuleField::Genre => {
                eval_text(track.genre.as_deref().unwrap_or(""), self.op, &self.value)
            }
            RuleField::ReleaseYear => {
                let Some(year) = parse_release_year(track.release_date.as_deref()) else {
                    return false;
                };
                let Some(target) = parse_u64(&self.value) else {
                    return false;
                };
                eval_u64(year, self.op, target)
            }
            RuleField::DurationSecs => {
                let Some(target) = parse_duration_secs(&self.value) else {
                    return false;
                };
                eval_u64(track.duration_ms / 1000, self.op, target)
            }
            RuleField::DateAddedDays => {
                let Some(added_unix) = track.date_added.as_deref().and_then(parse_iso_unix) else {
                    return false;
                };
                let Some(target_days) = parse_u64(&self.value) else {
                    return false;
                };
                let age_secs = ctx.now_unix.saturating_sub(added_unix);
                let age_days = age_secs / SECS_PER_DAY;
                let window_secs = target_days.saturating_mul(SECS_PER_DAY);
                match self.op {
                    RuleOp::WithinDays => age_secs <= window_secs,
                    RuleOp::OlderThanDays => age_secs > window_secs,
                    RuleOp::LessThan => age_secs < window_secs,
                    RuleOp::GreaterThan => age_secs > window_secs,
                    RuleOp::Equals => age_days == target_days,
                    RuleOp::NotEquals => age_days != target_days,
                    _ => false,
                }
            }
            RuleField::PlayCount => {
                let Some(target) = parse_u64(&self.value) else {
                    return false;
                };
                let count = u64::from(ctx.play_counts.get(&track.id).copied().unwrap_or(0));
                eval_u64(count, self.op, target)
            }
            RuleField::Favorite => eval_bool(
                ctx.favorites.contains(track.id.trim()),
                self.op,
                &self.value,
            ),
            RuleField::Explicit => eval_bool(track.explicit, self.op, &self.value),
            RuleField::Lossless => eval_bool(track.traits.lossless, self.op, &self.value),
            RuleField::HiResLossless => {
                eval_bool(track.traits.hi_res_lossless, self.op, &self.value)
            }
            RuleField::DolbyAtmos => eval_bool(track.traits.atmos, self.op, &self.value),
        }
    }

    pub fn summary(&self) -> String {
        let v = self.value.trim();
        if self.field.is_boolean() {
            return match self.op {
                RuleOp::IsTrue => self.field.label().to_string(),
                RuleOp::IsFalse => format!("Not {}", self.field.label()),
                other => format!("{} {}", self.field.label(), other.label()),
            };
        }
        if self.field == RuleField::DateAddedDays {
            let unit = if v == "1" { "day" } else { "days" };
            return match self.op {
                RuleOp::WithinDays => format!("Added within {v} {unit}"),
                RuleOp::OlderThanDays => format!("Added over {v} {unit} ago"),
                RuleOp::LessThan => format!("Date Added < {v} {unit}"),
                RuleOp::GreaterThan => format!("Date Added > {v} {unit}"),
                RuleOp::Equals => format!("Date Added = {v} {unit}"),
                other => format!("Date Added {} {v}", other.label()),
            };
        }
        let field = self.field.short_label();
        let suffix = if self.field == RuleField::DurationSecs && !v.contains(':') && !v.is_empty() {
            "s"
        } else {
            ""
        };
        match self.op {
            RuleOp::Contains => format!("{field} contains \u{201c}{v}\u{201d}"),
            RuleOp::NotContains => format!("{field} doesn't contain \u{201c}{v}\u{201d}"),
            RuleOp::Equals
                if matches!(
                    self.field,
                    RuleField::Title | RuleField::Artist | RuleField::Album | RuleField::Genre
                ) =>
            {
                format!("{field} is \u{201c}{v}\u{201d}")
            }
            RuleOp::NotEquals => format!("{field} isn't \u{201c}{v}\u{201d}"),
            RuleOp::GreaterThan => format!("{field} > {v}{suffix}"),
            RuleOp::LessThan => format!("{field} < {v}{suffix}"),
            RuleOp::Equals => format!("{field} = {v}{suffix}"),
            other => format!("{field} {} {v}", other.label()),
        }
    }
}

/// Sort key used to order evaluated smart playlist tracks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SmartSort {
    #[default]
    DateAdded,
    Title,
    Artist,
    Album,
    ReleaseYear,
    Duration,
    PlayCount,
}

impl SmartSort {
    pub const ALL: [SmartSort; 7] = [
        Self::DateAdded,
        Self::Title,
        Self::Artist,
        Self::Album,
        Self::ReleaseYear,
        Self::Duration,
        Self::PlayCount,
    ];

    pub const fn id(self) -> &'static str {
        match self {
            Self::DateAdded => "date-added",
            Self::Title => "title",
            Self::Artist => "artist",
            Self::Album => "album",
            Self::ReleaseYear => "release-year",
            Self::Duration => "duration",
            Self::PlayCount => "play-count",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::DateAdded => "Date Added",
            Self::Title => "Title",
            Self::Artist => "Artist",
            Self::Album => "Album",
            Self::ReleaseYear => "Release Year",
            Self::Duration => "Duration",
            Self::PlayCount => "Play Count",
        }
    }
}

/// Optional cap and ordering applied after rules filter the library.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SmartLimit {
    pub max_tracks: usize,
    #[serde(default)]
    pub sort_by: SmartSort,
    #[serde(default = "default_true")]
    pub descending: bool,
}

fn default_true() -> bool {
    true
}

/// Dynamic rule-based playlist stored locally in JSON.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SmartPlaylist {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub match_mode: MatchMode,
    #[serde(default)]
    pub rules: Vec<SmartRule>,
    #[serde(default)]
    pub limit: Option<SmartLimit>,
}

/// External runtime context supplied when evaluating a [`SmartPlaylist`].
pub struct EvalContext<'a> {
    pub favorites: &'a HashSet<String>,
    pub play_counts: &'a HashMap<String, u32>,
    pub now_unix: u64,
}

impl SmartPlaylist {
    /// Evaluates rules against `tracks`, deduplicates by track ID, sorts, and truncates to `limit`.
    pub fn evaluate(&self, tracks: &[Track], ctx: &EvalContext<'_>) -> Vec<Track> {
        let mut seen = HashSet::with_capacity(tracks.len());
        let mut matched: Vec<Track> = tracks
            .iter()
            .filter(|track| {
                if !track.id.is_empty() && !seen.insert(track.id.as_str()) {
                    return false;
                }
                if self.rules.is_empty() {
                    return true;
                }
                match self.match_mode {
                    MatchMode::All => self.rules.iter().all(|rule| rule.matches(track, ctx)),
                    MatchMode::Any => self.rules.iter().any(|rule| rule.matches(track, ctx)),
                }
            })
            .cloned()
            .collect();

        let (sort_by, descending) = match &self.limit {
            Some(limit) => (limit.sort_by, limit.descending),
            None => (SmartSort::DateAdded, true),
        };
        sort_tracks(&mut matched, sort_by, descending, ctx);

        if let Some(limit) = &self.limit {
            matched.truncate(limit.max_tracks);
        }
        matched
    }

    /// Human-readable one-line summary of the active rules and optional limit.
    fn format_rules(&self, include_single_prefix: bool) -> String {
        if self.rules.is_empty() {
            return "All library songs".to_string();
        }
        let parts: Vec<String> = self.rules.iter().map(SmartRule::summary).collect();
        if !include_single_prefix && parts.len() == 1 {
            parts.into_iter().next().unwrap_or_default()
        } else {
            format!(
                "{}: {}",
                self.match_mode.summary_prefix(),
                parts.join(" · ")
            )
        }
    }

    /// Concise human-readable description of just the rule conditions (omits redundant
    /// `All of:` / `Any of:` prefix for single-rule playlists).
    pub fn rules_summary(&self) -> String {
        self.format_rules(false)
    }

    /// Concise description of the optional track cap and sort order (`Limit 100 · Date Added ↓`).
    pub fn limit_summary(&self) -> Option<String> {
        let limit = self.limit.as_ref()?;
        let arrow = if limit.descending { "↓" } else { "↑" };
        Some(format!(
            "Limit {} · {} {arrow}",
            limit.max_tracks,
            limit.sort_by.label()
        ))
    }

    pub fn summary(&self) -> String {
        let mut text = self.format_rules(true);
        if let Some(limit) = &self.limit {
            let dir = if limit.descending { "desc" } else { "asc" };
            text.push_str(&format!(
                " · Limit {} ({} {dir})",
                limit.max_tracks,
                limit.sort_by.label()
            ));
        }
        text
    }
}

/// Starter smart playlists populated on first run.
pub fn default_smart_playlists() -> Vec<SmartPlaylist> {
    vec![
        SmartPlaylist {
            id: "smart-recent-30".into(),
            name: "Recently Added (30 Days)".into(),
            description: "Songs added to your library within the past 30 days.".into(),
            match_mode: MatchMode::All,
            rules: vec![SmartRule::new(
                RuleField::DateAddedDays,
                RuleOp::WithinDays,
                "30",
            )],
            limit: Some(SmartLimit {
                max_tracks: 100,
                sort_by: SmartSort::DateAdded,
                descending: true,
            }),
        },
        SmartPlaylist {
            id: "smart-lossless".into(),
            name: "Hi-Res & Lossless".into(),
            description: "Library songs available in Lossless or Hi-Res Lossless ALAC.".into(),
            match_mode: MatchMode::Any,
            rules: vec![
                SmartRule::new(RuleField::Lossless, RuleOp::IsTrue, ""),
                SmartRule::new(RuleField::HiResLossless, RuleOp::IsTrue, ""),
            ],
            limit: None,
        },
        SmartPlaylist {
            id: "smart-atmos".into(),
            name: "Dolby Atmos".into(),
            description: "Spatial Audio songs mixed in Dolby Atmos.".into(),
            match_mode: MatchMode::All,
            rules: vec![SmartRule::new(RuleField::DolbyAtmos, RuleOp::IsTrue, "")],
            limit: None,
        },
        SmartPlaylist {
            id: "smart-favorites".into(),
            name: "Favorite Songs (Smart)".into(),
            description: "Songs marked as favorites, sorted newest first.".into(),
            match_mode: MatchMode::All,
            rules: vec![SmartRule::new(RuleField::Favorite, RuleOp::IsTrue, "")],
            limit: None,
        },
    ]
}

// ── Persistence ──────────────────────────────────────────────────────────────

/// Default storage location: `~/.config/lyra/smart-playlists.json`.
pub fn default_path() -> Option<PathBuf> {
    dirs::config_dir().map(|d| d.join("lyra").join(FILE_NAME))
}

/// Loads smart playlists from the default config path, returning starter presets on first run.
pub fn load_default() -> Vec<SmartPlaylist> {
    match default_path() {
        Some(path) => load_smart_playlists(&path),
        None => default_smart_playlists(),
    }
}

/// Loads smart playlists from `path`. Missing files return [`default_smart_playlists`].
///
/// Parses entry-by-entry (`Vec<serde_json::Value>`) so a single unknown future rule skips
/// only that entry instead of erasing all playlists. Corrupt or partially unreadable files
/// are backed up to `smart-playlists.json.bak` without silently overwriting user data.
pub fn load_smart_playlists(path: &Path) -> Vec<SmartPlaylist> {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return default_smart_playlists();
        }
        Err(err) => {
            log::warn!("smart playlists: could not read {}: {err}", path.display());
            return default_smart_playlists();
        }
    };
    let values = match serde_json::from_slice::<Vec<serde_json::Value>>(&bytes) {
        Ok(values) => values,
        Err(err) => {
            let bak = crate::duplicates::backup_corrupt_file(path, true);
            log::warn!(
                "smart playlists: could not parse {}: {err} (backup: {:?}); using starter presets",
                path.display(),
                bak
            );
            return default_smart_playlists();
        }
    };
    let mut recovered = Vec::with_capacity(values.len());
    let mut skipped = 0usize;
    for value in &values {
        match serde_json::from_value::<SmartPlaylist>(value.clone()) {
            Ok(sp) => recovered.push(sp),
            Err(err) => {
                skipped += 1;
                log::warn!(
                    "smart playlists: skipping unreadable entry in {}: {err}",
                    path.display()
                );
            }
        }
    }
    if skipped > 0 {
        let bak = crate::duplicates::backup_corrupt_file(path, false);
        log::warn!(
            "smart playlists: skipped {skipped} unreadable entry/entries in {} (backup: {:?})",
            path.display(),
            bak
        );
    }
    if recovered.is_empty() && !values.is_empty() {
        return default_smart_playlists();
    }
    recovered
}

/// Persists `playlists` atomically to `path` with `0700` parent directory and `O_EXCL` `0600` file.
pub fn save_smart_playlists(path: &Path, playlists: &[SmartPlaylist]) -> Result<(), String> {
    let Some(dir) = path.parent() else {
        return Err(format!(
            "smart playlist path has no parent: {}",
            path.display()
        ));
    };
    std::fs::create_dir_all(dir)
        .map_err(|e| format!("couldn't create smart playlist directory: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("couldn't secure smart playlist directory: {e}"))?;
    }
    let json = serde_json::to_vec_pretty(playlists)
        .map_err(|e| format!("couldn't serialize smart playlists: {e}"))?;
    let tmp = unique_tmp_path(dir);
    let write_res = (|| -> std::io::Result<()> {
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
        file.write_all(&json)?;
        file.sync_all()?;
        std::fs::rename(&tmp, path)?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("couldn't save smart playlists: {e}"));
    }
    Ok(())
}

fn unique_tmp_path(dir: &Path) -> PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, AtomicOrdering::Relaxed);
    dir.join(format!(".{FILE_NAME}.{}.{seq}.tmp", std::process::id()))
}

// ── Evaluation & sorting helpers ─────────────────────────────────────────────

fn eval_text(haystack: &str, op: RuleOp, raw_needle: &str) -> bool {
    let needle = raw_needle.trim();
    match op {
        RuleOp::Contains => contains_ci(haystack, needle),
        RuleOp::NotContains => !contains_ci(haystack, needle),
        RuleOp::Equals => equals_ci(haystack.trim(), needle),
        RuleOp::NotEquals => !equals_ci(haystack.trim(), needle),
        _ => false,
    }
}

fn eval_u64(actual: u64, op: RuleOp, target: u64) -> bool {
    match op {
        RuleOp::GreaterThan => actual > target,
        RuleOp::LessThan => actual < target,
        RuleOp::Equals => actual == target,
        RuleOp::NotEquals => actual != target,
        _ => false,
    }
}

fn eval_bool(flag: bool, op: RuleOp, raw_value: &str) -> bool {
    match op {
        RuleOp::IsTrue => flag,
        RuleOp::IsFalse => !flag,
        RuleOp::Equals => parse_bool(raw_value).is_some_and(|want| flag == want),
        RuleOp::NotEquals => parse_bool(raw_value).is_some_and(|want| flag != want),
        _ => false,
    }
}

fn parse_bool(input: &str) -> Option<bool> {
    let s = input.trim();
    if s.eq_ignore_ascii_case("true") || s == "1" || s.eq_ignore_ascii_case("yes") {
        Some(true)
    } else if s.eq_ignore_ascii_case("false") || s == "0" || s.eq_ignore_ascii_case("no") {
        Some(false)
    } else {
        None
    }
}

fn parse_u64(input: &str) -> Option<u64> {
    input.trim().parse::<u64>().ok()
}

fn parse_duration_secs(input: &str) -> Option<u64> {
    let s = input.trim();
    if let Ok(secs) = s.parse::<u64>() {
        return Some(secs);
    }
    let (mins, secs) = s.split_once(':')?;
    let m: u64 = mins.trim().parse().ok()?;
    let sec: u64 = secs.trim().parse().ok()?;
    if sec >= 60 {
        return None;
    }
    Some(m.saturating_mul(60).saturating_add(sec))
}

fn contains_ci(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    let (h, n) = (haystack.as_bytes(), needle.as_bytes());
    if h.is_ascii() && n.is_ascii() {
        return h.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n));
    }
    haystack.to_lowercase().contains(&needle.to_lowercase())
}

fn equals_ci(a: &str, b: &str) -> bool {
    if a.is_ascii() && b.is_ascii() {
        return a.eq_ignore_ascii_case(b);
    }
    a.to_lowercase() == b.to_lowercase()
}

fn cmp_ci(a: &str, b: &str) -> Ordering {
    if a.is_ascii() && b.is_ascii() {
        for (ab, bb) in a.bytes().zip(b.bytes()) {
            let ord = ab.to_ascii_lowercase().cmp(&bb.to_ascii_lowercase());
            if ord != Ordering::Equal {
                return ord;
            }
        }
        return a.len().cmp(&b.len());
    }
    a.to_lowercase().cmp(&b.to_lowercase())
}

fn cmp_opt_u64(a: Option<u64>, b: Option<u64>, descending: bool) -> Ordering {
    match (a, b) {
        (Some(av), Some(bv)) => {
            if descending {
                bv.cmp(&av)
            } else {
                av.cmp(&bv)
            }
        }
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

fn sort_tracks(tracks: &mut [Track], sort_by: SmartSort, descending: bool, ctx: &EvalContext<'_>) {
    tracks.sort_by(|a, b| {
        let primary = match sort_by {
            SmartSort::DateAdded => {
                let da = a.date_added.as_deref().and_then(parse_iso_unix);
                let db = b.date_added.as_deref().and_then(parse_iso_unix);
                cmp_opt_u64(da, db, descending)
            }
            SmartSort::ReleaseYear => {
                let ya = parse_release_year(a.release_date.as_deref());
                let yb = parse_release_year(b.release_date.as_deref());
                cmp_opt_u64(ya, yb, descending)
            }
            SmartSort::Title => {
                let o = cmp_ci(&a.title, &b.title);
                if descending { o.reverse() } else { o }
            }
            SmartSort::Artist => {
                let o = cmp_ci(&a.artist, &b.artist);
                if descending { o.reverse() } else { o }
            }
            SmartSort::Album => {
                let o = cmp_ci(&a.album, &b.album);
                if descending { o.reverse() } else { o }
            }
            SmartSort::Duration => {
                let o = a.duration_ms.cmp(&b.duration_ms);
                if descending { o.reverse() } else { o }
            }
            SmartSort::PlayCount => {
                let pa = ctx.play_counts.get(&a.id).copied().unwrap_or(0);
                let pb = ctx.play_counts.get(&b.id).copied().unwrap_or(0);
                let o = pa.cmp(&pb);
                if descending { o.reverse() } else { o }
            }
        };
        primary
            .then_with(|| cmp_ci(&a.title, &b.title))
            .then_with(|| cmp_ci(&a.artist, &b.artist))
            .then_with(|| a.id.cmp(&b.id))
    });
}

/// Extracts the 4-digit year from an ISO release date (`YYYY`, `YYYY-MM`, `YYYY-MM-DD`, RFC3339).
pub fn parse_release_year(iso: Option<&str>) -> Option<u64> {
    let raw = iso?.trim();
    let year_part = raw.split(['-', 'T', ' ']).next()?;
    if year_part.len() != 4 || !year_part.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let year: u64 = year_part.parse().ok()?;
    (1000..=2999).contains(&year).then_some(year)
}

/// Parses an ISO-8601 date (`YYYY-MM-DD`) or RFC3339 timestamp (`YYYY-MM-DDTHH:MM:SSZ` or offset)
/// into seconds since the Unix epoch.
pub fn parse_iso_unix(input: &str) -> Option<u64> {
    let s = input.trim();
    if s.len() < 10 {
        return None;
    }
    let (date_str, time_str) = match s.find(['T', 't', ' ']) {
        Some(idx) => (&s[..idx], Some(&s[idx + 1..])),
        None => (s, None),
    };
    let mut date_parts = date_str.split('-');
    let year: i64 = date_parts.next()?.parse().ok()?;
    let month: u32 = date_parts.next()?.parse().ok()?;
    let day: u32 = date_parts.next()?.parse().ok()?;
    if date_parts.next().is_some() {
        return None;
    }
    if !(1970..=9999).contains(&year) || !(1..=12).contains(&month) {
        return None;
    }
    let max_day = days_in_month(year, month);
    if day < 1 || day > max_day {
        return None;
    }
    let days = days_from_civil(year, month, day);
    let mut secs = days.checked_mul(SECS_PER_DAY as i64)?;

    if let Some(time_part) = time_str
        && !time_part.is_empty()
    {
        let (hms, offset_secs) = split_tz(time_part)?;
        let hms_core = hms.split('.').next().unwrap_or(hms);
        let mut t_parts = hms_core.split(':');
        let hour: i64 = t_parts.next()?.parse().ok()?;
        let min: i64 = t_parts.next()?.parse().ok()?;
        let sec: i64 = t_parts.next().unwrap_or("0").parse().ok()?;
        if t_parts.next().is_some()
            || !(0..=23).contains(&hour)
            || !(0..=59).contains(&min)
            || !(0..=60).contains(&sec)
        {
            return None;
        }
        secs = secs
            .checked_add(hour * 3600 + min * 60 + sec)?
            .checked_sub(offset_secs)?;
    }

    u64::try_from(secs).ok()
}

fn split_tz(time_part: &str) -> Option<(&str, i64)> {
    if let Some(stripped) = time_part
        .strip_suffix('Z')
        .or_else(|| time_part.strip_suffix('z'))
    {
        return Some((stripped, 0));
    }
    if let Some(pos) = time_part.rfind(['+', '-']) {
        let sign = if time_part.as_bytes()[pos] == b'-' {
            -1i64
        } else {
            1i64
        };
        let tz = &time_part[pos + 1..];
        let (th, tm) = match tz.split_once(':') {
            Some((h, m)) => (h, m),
            None if tz.len() == 4 => (&tz[..2], &tz[2..]),
            _ => return None,
        };
        let hours: i64 = th.parse().ok()?;
        let mins: i64 = tm.parse().ok()?;
        if !(0..=23).contains(&hours) || !(0..=59).contains(&mins) {
            return None;
        }
        return Some((&time_part[..pos], sign * (hours * 3600 + mins * 60)));
    }
    Some((time_part, 0))
}

fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        _ => 0,
    }
}

/// Howard Hinnant's civil-to-days algorithm (days since 1970-01-01).
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = (y - era * 400) as u64;
    let m = u64::from(month);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + u64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe as i64 - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;
    use lyra_core::AudioTraits;

    fn sample_tracks() -> Vec<Track> {
        vec![
            Track {
                id: "t1".into(),
                title: "Neon Rain".into(),
                artist: "Neon Tides".into(),
                album: "Midnight Arcade".into(),
                genre: Some("Electronic".into()),
                release_date: Some("2026-06-15".into()),
                date_added: Some("2026-12-10T12:00:00Z".into()),
                duration_ms: 210_000,
                explicit: false,
                traits: AudioTraits {
                    lossless: true,
                    hi_res_lossless: true,
                    atmos: true,
                },
                ..Track::default()
            },
            Track {
                id: "t2".into(),
                title: "Glass Waltz".into(),
                artist: "Aurelie Vance".into(),
                album: "Glass Gardens".into(),
                genre: Some("Classical".into()),
                release_date: Some("2022-03-01".into()),
                date_added: Some("2026-11-01T12:00:00Z".into()),
                duration_ms: 320_000,
                explicit: false,
                traits: AudioTraits {
                    lossless: true,
                    hi_res_lossless: false,
                    atmos: false,
                },
                ..Track::default()
            },
            Track {
                id: "t3".into(),
                title: "Static Fire".into(),
                artist: "Kairo".into(),
                album: "Velvet Static".into(),
                genre: Some("Hip-Hop/Rap".into()),
                release_date: Some("2024-09-10".into()),
                date_added: Some("2026-12-18".into()),
                duration_ms: 145_000,
                explicit: true,
                traits: AudioTraits {
                    lossless: false,
                    hi_res_lossless: false,
                    atmos: true,
                },
                ..Track::default()
            },
            Track {
                id: "t4".into(),
                title: "Quiet Harbor".into(),
                artist: "Sable".into(),
                album: "Afterglow Theory".into(),
                genre: Some("Electronic".into()),
                release_date: Some("2019-11-20".into()),
                date_added: None,
                duration_ms: 240_000,
                explicit: false,
                traits: AudioTraits {
                    lossless: false,
                    hi_res_lossless: false,
                    atmos: false,
                },
                ..Track::default()
            },
        ]
    }

    fn eval_ids(sp: &SmartPlaylist, tracks: &[Track], ctx: &EvalContext<'_>) -> Vec<String> {
        sp.evaluate(tracks, ctx).into_iter().map(|t| t.id).collect()
    }

    fn rule_playlist(rule: SmartRule) -> SmartPlaylist {
        SmartPlaylist {
            id: "test".into(),
            name: "Test".into(),
            description: String::new(),
            match_mode: MatchMode::All,
            rules: vec![rule],
            limit: None,
        }
    }

    #[test]
    fn parses_iso_dates_and_rfc3339_timestamps() {
        assert_eq!(parse_iso_unix("1970-01-01"), Some(0));
        assert_eq!(parse_iso_unix("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_iso_unix("1970-01-02T00:00:00Z"), Some(86_400));
        assert_eq!(
            parse_iso_unix("2026-12-19T00:00:00Z"),
            parse_iso_unix("2026-12-19")
        );
        assert_eq!(
            parse_iso_unix("2026-12-19T02:00:00+02:00"),
            parse_iso_unix("2026-12-19T00:00:00Z")
        );
        assert_eq!(
            parse_iso_unix("2026-12-18T19:00:00-05:00"),
            parse_iso_unix("2026-12-19T00:00:00Z")
        );
        assert_eq!(
            parse_iso_unix("2024-02-29T12:30:45.123Z"),
            parse_iso_unix("2024-02-29T12:30:45Z")
        );
        assert_eq!(parse_iso_unix("2023-02-29"), None);
        assert_eq!(parse_iso_unix("not-a-date"), None);
    }

    #[test]
    fn every_text_field_and_operator_evaluates_case_insensitively() {
        let tracks = sample_tracks();
        let favs = HashSet::new();
        let counts = HashMap::new();
        let now = parse_iso_unix("2026-12-19T12:00:00Z").unwrap();
        let ctx = EvalContext {
            favorites: &favs,
            play_counts: &counts,
            now_unix: now,
        };

        assert_eq!(
            eval_ids(
                &rule_playlist(SmartRule::new(RuleField::Title, RuleOp::Contains, "rain")),
                &tracks,
                &ctx
            ),
            vec!["t1"]
        );
        assert_eq!(
            eval_ids(
                &rule_playlist(SmartRule::new(RuleField::Title, RuleOp::NotContains, "a")),
                &tracks,
                &ctx
            ),
            Vec::<String>::new()
        );
        assert_eq!(
            eval_ids(
                &rule_playlist(SmartRule::new(
                    RuleField::Artist,
                    RuleOp::Equals,
                    "aurelie vance"
                )),
                &tracks,
                &ctx
            ),
            vec!["t2"]
        );
        assert_eq!(
            eval_ids(
                &rule_playlist(SmartRule::new(
                    RuleField::Artist,
                    RuleOp::NotEquals,
                    "kairo"
                )),
                &tracks,
                &ctx
            ),
            vec!["t1", "t2", "t4"]
        );
        assert_eq!(
            eval_ids(
                &rule_playlist(SmartRule::new(RuleField::Album, RuleOp::Contains, "velvet")),
                &tracks,
                &ctx
            ),
            vec!["t3"]
        );
        assert_eq!(
            eval_ids(
                &rule_playlist(SmartRule::new(
                    RuleField::Genre,
                    RuleOp::Equals,
                    "electronic"
                )),
                &tracks,
                &ctx
            ),
            vec!["t1", "t4"]
        );
        assert_eq!(
            eval_ids(
                &rule_playlist(SmartRule::new(
                    RuleField::Genre,
                    RuleOp::NotContains,
                    "electronic"
                )),
                &tracks,
                &ctx
            ),
            vec!["t3", "t2"]
        );
    }

    #[test]
    fn every_numeric_field_and_operator_evaluates_accurately() {
        let tracks = sample_tracks();
        let favs = HashSet::new();
        let mut counts = HashMap::new();
        counts.insert("t1".into(), 12);
        counts.insert("t2".into(), 5);
        counts.insert("t3".into(), 0);
        let now = parse_iso_unix("2026-12-19T12:00:00Z").unwrap();
        let ctx = EvalContext {
            favorites: &favs,
            play_counts: &counts,
            now_unix: now,
        };

        // ReleaseYear
        assert_eq!(
            eval_ids(
                &rule_playlist(SmartRule::new(
                    RuleField::ReleaseYear,
                    RuleOp::GreaterThan,
                    "2023"
                )),
                &tracks,
                &ctx
            ),
            vec!["t3", "t1"]
        );
        assert_eq!(
            eval_ids(
                &rule_playlist(SmartRule::new(
                    RuleField::ReleaseYear,
                    RuleOp::LessThan,
                    "2022"
                )),
                &tracks,
                &ctx
            ),
            vec!["t4"]
        );
        assert_eq!(
            eval_ids(
                &rule_playlist(SmartRule::new(
                    RuleField::ReleaseYear,
                    RuleOp::Equals,
                    "2022"
                )),
                &tracks,
                &ctx
            ),
            vec!["t2"]
        );

        // DurationSecs (t1=210, t2=320, t3=145, t4=240)
        assert_eq!(
            eval_ids(
                &rule_playlist(SmartRule::new(
                    RuleField::DurationSecs,
                    RuleOp::GreaterThan,
                    "230"
                )),
                &tracks,
                &ctx
            ),
            vec!["t2", "t4"]
        );
        assert_eq!(
            eval_ids(
                &rule_playlist(SmartRule::new(
                    RuleField::DurationSecs,
                    RuleOp::LessThan,
                    "200"
                )),
                &tracks,
                &ctx
            ),
            vec!["t3"]
        );
        assert_eq!(
            eval_ids(
                &rule_playlist(SmartRule::new(
                    RuleField::DurationSecs,
                    RuleOp::Equals,
                    "210"
                )),
                &tracks,
                &ctx
            ),
            vec!["t1"]
        );

        // DateAddedDays (now = 2026-12-19T12:00Z; t1 = 9d, t2 = 48d, t3 = 1.5d, t4 = None)
        assert_eq!(
            eval_ids(
                &rule_playlist(SmartRule::new(
                    RuleField::DateAddedDays,
                    RuleOp::WithinDays,
                    "30"
                )),
                &tracks,
                &ctx
            ),
            vec!["t3", "t1"]
        );
        assert_eq!(
            eval_ids(
                &rule_playlist(SmartRule::new(
                    RuleField::DateAddedDays,
                    RuleOp::OlderThanDays,
                    "30"
                )),
                &tracks,
                &ctx
            ),
            vec!["t2"]
        );
        assert_eq!(
            eval_ids(
                &rule_playlist(SmartRule::new(
                    RuleField::DateAddedDays,
                    RuleOp::LessThan,
                    "9"
                )),
                &tracks,
                &ctx
            ),
            vec!["t3"]
        );
        assert_eq!(
            eval_ids(
                &rule_playlist(SmartRule::new(
                    RuleField::DateAddedDays,
                    RuleOp::Equals,
                    "9"
                )),
                &tracks,
                &ctx
            ),
            vec!["t1"]
        );
        assert_eq!(
            eval_ids(
                &rule_playlist(SmartRule::new(
                    RuleField::DateAddedDays,
                    RuleOp::GreaterThan,
                    "10"
                )),
                &tracks,
                &ctx
            ),
            vec!["t2"]
        );

        // PlayCount
        assert_eq!(
            eval_ids(
                &rule_playlist(SmartRule::new(
                    RuleField::PlayCount,
                    RuleOp::GreaterThan,
                    "5"
                )),
                &tracks,
                &ctx
            ),
            vec!["t1"]
        );
        assert_eq!(
            eval_ids(
                &rule_playlist(SmartRule::new(RuleField::PlayCount, RuleOp::Equals, "5")),
                &tracks,
                &ctx
            ),
            vec!["t2"]
        );
        assert_eq!(
            eval_ids(
                &rule_playlist(SmartRule::new(RuleField::PlayCount, RuleOp::LessThan, "1")),
                &tracks,
                &ctx
            ),
            vec!["t3", "t4"]
        );
    }

    #[test]
    fn every_boolean_field_and_operator_evaluates_accurately() {
        let tracks = sample_tracks();
        let mut favs = HashSet::new();
        favs.insert("t2".into());
        favs.insert("t4".into());
        let counts = HashMap::new();
        let now = parse_iso_unix("2026-12-19T12:00:00Z").unwrap();
        let ctx = EvalContext {
            favorites: &favs,
            play_counts: &counts,
            now_unix: now,
        };

        assert_eq!(
            eval_ids(
                &rule_playlist(SmartRule::new(RuleField::Favorite, RuleOp::IsTrue, "")),
                &tracks,
                &ctx
            ),
            vec!["t2", "t4"]
        );
        assert_eq!(
            eval_ids(
                &rule_playlist(SmartRule::new(RuleField::Favorite, RuleOp::IsFalse, "")),
                &tracks,
                &ctx
            ),
            vec!["t3", "t1"]
        );
        assert_eq!(
            eval_ids(
                &rule_playlist(SmartRule::new(RuleField::Explicit, RuleOp::IsTrue, "")),
                &tracks,
                &ctx
            ),
            vec!["t3"]
        );
        assert_eq!(
            eval_ids(
                &rule_playlist(SmartRule::new(RuleField::Explicit, RuleOp::IsFalse, "")),
                &tracks,
                &ctx
            ),
            vec!["t1", "t2", "t4"]
        );
        assert_eq!(
            eval_ids(
                &rule_playlist(SmartRule::new(RuleField::Lossless, RuleOp::IsTrue, "")),
                &tracks,
                &ctx
            ),
            vec!["t1", "t2"]
        );
        assert_eq!(
            eval_ids(
                &rule_playlist(SmartRule::new(RuleField::Lossless, RuleOp::IsFalse, "")),
                &tracks,
                &ctx
            ),
            vec!["t3", "t4"]
        );
        assert_eq!(
            eval_ids(
                &rule_playlist(SmartRule::new(RuleField::HiResLossless, RuleOp::IsTrue, "")),
                &tracks,
                &ctx
            ),
            vec!["t1"]
        );
        assert_eq!(
            eval_ids(
                &rule_playlist(SmartRule::new(RuleField::DolbyAtmos, RuleOp::IsTrue, "")),
                &tracks,
                &ctx
            ),
            vec!["t3", "t1"]
        );
        assert_eq!(
            eval_ids(
                &rule_playlist(SmartRule::new(RuleField::DolbyAtmos, RuleOp::IsFalse, "")),
                &tracks,
                &ctx
            ),
            vec!["t2", "t4"]
        );
    }

    #[test]
    fn match_mode_empty_rules_dedup_sorting_and_limit_work() {
        let mut tracks = sample_tracks();
        tracks.push(tracks[0].clone()); // duplicate t1
        let favs = HashSet::new();
        let mut counts = HashMap::new();
        counts.insert("t1".into(), 10);
        counts.insert("t2".into(), 3);
        counts.insert("t3".into(), 20);
        counts.insert("t4".into(), 1);
        let now = parse_iso_unix("2026-12-19T12:00:00Z").unwrap();
        let ctx = EvalContext {
            favorites: &favs,
            play_counts: &counts,
            now_unix: now,
        };

        // Empty rules match all tracks and deduplicate by ID.
        let empty = SmartPlaylist {
            id: "all".into(),
            name: "All".into(),
            description: String::new(),
            match_mode: MatchMode::All,
            rules: vec![],
            limit: None,
        };
        assert_eq!(
            eval_ids(&empty, &tracks, &ctx),
            vec!["t3", "t1", "t2", "t4"]
        );

        // MatchMode::All vs MatchMode::Any
        let rules = vec![
            SmartRule::new(RuleField::Genre, RuleOp::Equals, "Electronic"),
            SmartRule::new(RuleField::DolbyAtmos, RuleOp::IsTrue, ""),
        ];
        let all_sp = SmartPlaylist {
            match_mode: MatchMode::All,
            rules: rules.clone(),
            ..empty.clone()
        };
        assert_eq!(eval_ids(&all_sp, &tracks, &ctx), vec!["t1"]);

        let any_sp = SmartPlaylist {
            match_mode: MatchMode::Any,
            rules,
            ..empty.clone()
        };
        assert_eq!(eval_ids(&any_sp, &tracks, &ctx), vec!["t3", "t1", "t4"]);

        // Sort + SmartLimit truncation across sort modes
        let top_played = SmartPlaylist {
            limit: Some(SmartLimit {
                max_tracks: 2,
                sort_by: SmartSort::PlayCount,
                descending: true,
            }),
            ..empty.clone()
        };
        assert_eq!(eval_ids(&top_played, &tracks, &ctx), vec!["t3", "t1"]);

        let by_title_asc = SmartPlaylist {
            limit: Some(SmartLimit {
                max_tracks: 4,
                sort_by: SmartSort::Title,
                descending: false,
            }),
            ..empty.clone()
        };
        assert_eq!(
            eval_ids(&by_title_asc, &tracks, &ctx),
            vec!["t2", "t1", "t4", "t3"]
        );

        let by_duration_asc = SmartPlaylist {
            limit: Some(SmartLimit {
                max_tracks: 2,
                sort_by: SmartSort::Duration,
                descending: false,
            }),
            ..empty.clone()
        };
        assert_eq!(eval_ids(&by_duration_asc, &tracks, &ctx), vec!["t3", "t1"]);

        let by_release_desc = SmartPlaylist {
            limit: Some(SmartLimit {
                max_tracks: 3,
                sort_by: SmartSort::ReleaseYear,
                descending: true,
            }),
            ..empty
        };
        assert_eq!(
            eval_ids(&by_release_desc, &tracks, &ctx),
            vec!["t1", "t3", "t2"]
        );
    }

    #[test]
    fn valid_ops_and_summary_cover_all_fields() {
        for field in RuleField::ALL {
            assert!(
                field.valid_ops().contains(&field.default_op()),
                "default_op must be in valid_ops for {field:?}"
            );
        }
        let sp = SmartPlaylist {
            id: "s".into(),
            name: "Fresh Lossless".into(),
            description: String::new(),
            match_mode: MatchMode::All,
            rules: vec![
                SmartRule::new(RuleField::DateAddedDays, RuleOp::WithinDays, "30"),
                SmartRule::new(RuleField::Lossless, RuleOp::IsTrue, ""),
            ],
            limit: None,
        };
        assert_eq!(sp.summary(), "All of: Added within 30 days · Lossless");
    }

    #[test]
    fn persistence_round_trips_with_strict_unix_permissions_and_defaults() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("lyra");
        let file = dir.join(FILE_NAME);

        // Missing file populates starter presets.
        let defaults = load_smart_playlists(&file);
        assert_eq!(defaults.len(), 4);
        assert_eq!(defaults[0].id, "smart-recent-30");
        assert_eq!(defaults[1].id, "smart-lossless");
        assert_eq!(defaults[2].id, "smart-atmos");
        assert_eq!(defaults[3].id, "smart-favorites");

        // Save custom list and verify round-trip + permissions + no lingering temp files.
        let mut custom = defaults;
        custom.push(SmartPlaylist {
            id: "smart-custom".into(),
            name: "Night Electronic".into(),
            description: "Late night synth tracks".into(),
            match_mode: MatchMode::All,
            rules: vec![
                SmartRule::new(RuleField::Genre, RuleOp::Contains, "Electronic"),
                SmartRule::new(RuleField::DurationSecs, RuleOp::GreaterThan, "180"),
            ],
            limit: Some(SmartLimit {
                max_tracks: 50,
                sort_by: SmartSort::ReleaseYear,
                descending: true,
            }),
        });
        save_smart_playlists(&file, &custom).unwrap();

        let reloaded = load_smart_playlists(&file);
        assert_eq!(reloaded, custom);

        let entries: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, vec![FILE_NAME.to_string()]);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let dir_mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
            assert_eq!(dir_mode, 0o700, "smart playlist dir must be 0700");
            let file_mode = std::fs::metadata(&file).unwrap().permissions().mode() & 0o777;
            assert_eq!(file_mode, 0o600, "smart-playlists.json must be 0600");
        }
    }

    #[test]
    fn corrupt_and_partial_smart_playlists_json_back_up_and_recover() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join(FILE_NAME);
        let bak = root.path().join(format!("{FILE_NAME}.bak"));

        // 1. Malformed JSON is backed up to smart-playlists.json.bak and falls back to presets.
        let corrupt = b"{not an array!!!";
        std::fs::write(&file, corrupt).unwrap();
        let loaded = load_smart_playlists(&file);
        assert_eq!(loaded.len(), default_smart_playlists().len());
        assert!(
            bak.exists(),
            "corrupt smart-playlists.json must back up to .bak"
        );
        assert_eq!(std::fs::read(&bak).unwrap(), corrupt);
        let _ = std::fs::remove_file(&bak);

        // 2. Partial entry with an unknown future RuleField skips only that entry, keeping
        //    valid user playlists intact and backing up the original file to .bak.
        let partial = serde_json::json!([
            {
                "id": "smart-good",
                "name": "Keep Me",
                "description": "",
                "match_mode": "All",
                "rules": [{"field": "Genre", "op": "Contains", "value": "Jazz"}],
                "limit": null
            },
            {
                "id": "smart-future",
                "name": "Future Rule",
                "description": "",
                "match_mode": "All",
                "rules": [{"field": "BpmTempo", "op": "GreaterThan", "value": "120"}],
                "limit": null
            }
        ]);
        let raw_partial = serde_json::to_vec_pretty(&partial).unwrap();
        std::fs::write(&file, &raw_partial).unwrap();

        let recovered = load_smart_playlists(&file);
        assert_eq!(recovered.len(), 1);
        assert_eq!(recovered[0].id, "smart-good");
        assert_eq!(recovered[0].name, "Keep Me");
        assert!(
            bak.exists(),
            "partial recovery must back up original to .bak"
        );
        assert_eq!(std::fs::read(&bak).unwrap(), raw_partial);
    }

    #[test]
    fn rule_validation_rejects_blank_text_and_invalid_numbers() {
        assert!(
            SmartRule::new(RuleField::Genre, RuleOp::Contains, "   ")
                .validate()
                .is_some()
        );
        assert!(
            SmartRule::new(RuleField::Title, RuleOp::Equals, "")
                .validate()
                .is_some()
        );
        assert!(
            SmartRule::new(RuleField::Genre, RuleOp::Contains, "Electronic")
                .validate()
                .is_none()
        );

        assert!(
            SmartRule::new(RuleField::ReleaseYear, RuleOp::GreaterThan, "abc")
                .validate()
                .is_some()
        );
        assert!(
            SmartRule::new(RuleField::ReleaseYear, RuleOp::Equals, "99")
                .validate()
                .is_some()
        );
        assert!(
            SmartRule::new(RuleField::ReleaseYear, RuleOp::Equals, "2024")
                .validate()
                .is_none()
        );

        assert!(
            SmartRule::new(RuleField::DurationSecs, RuleOp::GreaterThan, "3:75")
                .validate()
                .is_some()
        );
        assert!(
            SmartRule::new(RuleField::DurationSecs, RuleOp::GreaterThan, "3:30")
                .validate()
                .is_none()
        );
        assert!(
            SmartRule::new(RuleField::DateAddedDays, RuleOp::WithinDays, "-5")
                .validate()
                .is_some()
        );
        assert!(
            SmartRule::new(RuleField::PlayCount, RuleOp::GreaterThan, "")
                .validate()
                .is_some()
        );
        assert!(
            SmartRule::new(RuleField::DolbyAtmos, RuleOp::IsTrue, "")
                .validate()
                .is_none()
        );
    }
}
