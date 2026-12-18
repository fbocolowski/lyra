//! Duration, progress bar, text truncation, and human/JSON output formatters.

use std::fmt::Write as _;

use lyra_core::{Album, Artist, Lyrics, Playlist, SearchResults, Track};
use lyra_mpris::{ControlStatus, QueueEntry};

use crate::cli::SearchType;

/// Formats milliseconds as `m:ss` or `h:mm:ss`.
pub fn format_duration_ms(ms: u64) -> String {
    let total_secs = ms / 1_000;
    let hours = total_secs / 3_600;
    let mins = (total_secs % 3_600) / 60;
    let secs = total_secs % 60;
    if hours > 0 {
        format!("{hours}:{mins:02}:{secs:02}")
    } else {
        format!("{mins}:{secs:02}")
    }
}

/// Renders an ASCII/Unicode progress bar of `width` cells (excluding brackets).
pub fn format_progress_bar(position_ms: u64, duration_ms: u64, width: usize) -> String {
    if width == 0 {
        return String::new();
    }
    let filled = if duration_ms == 0 {
        0
    } else {
        let clamped = position_ms.min(duration_ms);
        ((clamped as u128 * width as u128) / duration_ms as u128) as usize
    };
    let filled = filled.min(width);
    let mut out = String::with_capacity(width * 3 + 2);
    out.push('[');
    for _ in 0..filled {
        out.push('█');
    }
    for _ in filled..width {
        out.push('░');
    }
    out.push(']');
    out
}

/// Truncates `text` to at most `max_chars` Unicode scalar values, appending `…` if cut.
pub fn truncate_text(text: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_string();
    }
    if max_chars == 1 {
        return "…".to_string();
    }
    let mut out: String = text.chars().take(max_chars - 1).collect();
    out.push('…');
    out
}

/// Pads `text` on the right with spaces to exactly `width` characters, truncating first if wider.
pub fn pad_column(text: &str, width: usize) -> String {
    let cut = truncate_text(text, width);
    let len = cut.chars().count();
    if len >= width {
        return cut;
    }
    let mut out = String::with_capacity(cut.len() + (width - len));
    out.push_str(&cut);
    for _ in len..width {
        out.push(' ');
    }
    out
}

pub fn state_icon(state: &str) -> &'static str {
    match state {
        "Playing" => "▶",
        "Paused" => "⏸",
        _ => "■",
    }
}

pub fn format_status_human(status: &ControlStatus) -> String {
    let mut out = String::new();
    let icon = state_icon(&status.state);
    let vol_pct = (status.volume.clamp(0.0, 1.0) * 100.0).round() as u8;

    let Some(title) = status.title.as_deref().filter(|s| !s.is_empty()) else {
        let _ = writeln!(
            out,
            "{icon} {} (nothing playing)  Vol: {vol_pct}%",
            status.state
        );
        return out;
    };

    let artist = status.artist.as_deref().unwrap_or("Unknown Artist");
    let album = status.album.as_deref().unwrap_or("");

    let _ = writeln!(out, "{icon} {} — {title}", status.state);
    if album.is_empty() {
        let _ = writeln!(out, "  Artist:   {artist}");
    } else {
        let _ = writeln!(out, "  Artist:   {artist}");
        let _ = writeln!(out, "  Album:    {album}");
    }
    if let Some(id) = status.track_id.as_deref().filter(|s| !s.is_empty()) {
        let _ = writeln!(out, "  Track ID: {id}");
    }

    let bar = format_progress_bar(status.position_ms, status.duration_ms, 28);
    let pos = format_duration_ms(status.position_ms);
    let dur = format_duration_ms(status.duration_ms);
    let _ = writeln!(out, "  Progress: {bar} {pos} / {dur}");

    let mut meta = vec![format!("Vol {vol_pct}%")];
    if status.shuffle {
        meta.push("Shuffle".to_string());
    }
    if status.repeat != lyra_mpris::RepeatMode::Off {
        meta.push(format!("Repeat {}", status.repeat.as_str()));
    }
    if let Some(q) = &status.quality
        && !q.label.is_empty()
    {
        meta.push(q.label.clone());
    }
    let _ = writeln!(out, "  Info:     {}", meta.join(" · "));
    out
}

pub fn format_queue_human(entries: &[QueueEntry]) -> String {
    if entries.is_empty() {
        return "Queue is empty.\n".to_string();
    }
    let mut out = String::new();
    for (idx, entry) in entries.iter().enumerate() {
        let marker = if entry.current { "▶" } else { " " };
        let dur = format_duration_ms(entry.duration_ms);
        let _ = writeln!(
            out,
            "{marker} {:>2}. {} — {} ({}) [{}]",
            idx + 1,
            entry.title,
            entry.artist,
            dur,
            entry.id
        );
    }
    out
}

pub fn format_search_human(results: &SearchResults, kind: SearchType, limit: usize) -> String {
    let mut out = String::new();
    let show_songs = matches!(kind, SearchType::All | SearchType::Songs);
    let show_albums = matches!(kind, SearchType::All | SearchType::Albums);
    let show_artists = matches!(kind, SearchType::All | SearchType::Artists);
    let show_playlists = matches!(kind, SearchType::All | SearchType::Playlists);

    if show_songs && !results.songs.is_empty() {
        let _ = writeln!(out, "Songs:");
        for (i, t) in results.songs.iter().take(limit).enumerate() {
            let _ = writeln!(
                out,
                "  {:>2}. {} — {} ({}) [{}]",
                i + 1,
                t.title,
                t.artist,
                format_duration_ms(t.duration_ms),
                t.id
            );
        }
    }
    if show_albums && !results.albums.is_empty() {
        if !out.is_empty() {
            out.push('\n');
        }
        let _ = writeln!(out, "Albums:");
        for (i, a) in results.albums.iter().take(limit).enumerate() {
            let year = a
                .release_year
                .map(|y| format!(" ({y})"))
                .unwrap_or_default();
            let _ = writeln!(
                out,
                "  {:>2}. {} — {}{year} [{}]",
                i + 1,
                a.title,
                a.artist,
                a.id
            );
        }
    }
    if show_artists && !results.artists.is_empty() {
        if !out.is_empty() {
            out.push('\n');
        }
        let _ = writeln!(out, "Artists:");
        for (i, a) in results.artists.iter().take(limit).enumerate() {
            let genre = a
                .genre
                .as_deref()
                .map(|g| format!(" · {g}"))
                .unwrap_or_default();
            let _ = writeln!(out, "  {:>2}. {}{genre} [{}]", i + 1, a.name, a.id);
        }
    }
    if show_playlists && !results.playlists.is_empty() {
        if !out.is_empty() {
            out.push('\n');
        }
        let _ = writeln!(out, "Playlists:");
        for (i, p) in results.playlists.iter().take(limit).enumerate() {
            let curator = if p.curator.is_empty() {
                String::new()
            } else {
                format!(" — {}", p.curator)
            };
            let _ = writeln!(out, "  {:>2}. {}{curator} [{}]", i + 1, p.title, p.id);
        }
    }

    if out.is_empty() {
        "No results found.\n".to_string()
    } else {
        out
    }
}

pub fn format_tracks_human(heading: &str, tracks: &[Track]) -> String {
    if tracks.is_empty() {
        return format!("{heading}: (empty)\n");
    }
    let mut out = String::new();
    let _ = writeln!(out, "{heading} ({}):", tracks.len());
    for (i, t) in tracks.iter().enumerate() {
        let num = t.track_number.map(|n| n as usize).unwrap_or(i + 1);
        let avail = if t.playable() { "" } else { " [unavailable]" };
        let _ = writeln!(
            out,
            "  {:>2}. {} — {} ({}){} [{}]",
            num,
            t.title,
            t.artist,
            format_duration_ms(t.duration_ms),
            avail,
            t.id
        );
    }
    out
}

pub fn format_albums_human(heading: &str, albums: &[Album]) -> String {
    if albums.is_empty() {
        return format!("{heading}: (empty)\n");
    }
    let mut out = String::new();
    let _ = writeln!(out, "{heading} ({}):", albums.len());
    for (i, a) in albums.iter().enumerate() {
        let year = a
            .release_year
            .map(|y| format!(" ({y})"))
            .unwrap_or_default();
        let _ = writeln!(
            out,
            "  {:>2}. {} — {}{year} [{}]",
            i + 1,
            a.title,
            a.artist,
            a.id
        );
    }
    out
}

pub fn format_artists_human(heading: &str, artists: &[Artist]) -> String {
    if artists.is_empty() {
        return format!("{heading}: (empty)\n");
    }
    let mut out = String::new();
    let _ = writeln!(out, "{heading} ({}):", artists.len());
    for (i, a) in artists.iter().enumerate() {
        let genre = a
            .genre
            .as_deref()
            .map(|g| format!(" · {g}"))
            .unwrap_or_default();
        let _ = writeln!(out, "  {:>2}. {}{genre} [{}]", i + 1, a.name, a.id);
    }
    out
}

pub fn format_playlists_human(heading: &str, playlists: &[Playlist]) -> String {
    if playlists.is_empty() {
        return format!("{heading}: (empty)\n");
    }
    let mut out = String::new();
    let _ = writeln!(out, "{heading} ({}):", playlists.len());
    for (i, p) in playlists.iter().enumerate() {
        let curator = if p.curator.is_empty() {
            String::new()
        } else {
            format!(" — {}", p.curator)
        };
        let _ = writeln!(out, "  {:>2}. {}{curator} [{}]", i + 1, p.title, p.id);
    }
    out
}

pub fn format_album_detail_human(album: &Album) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "{} — {} [{}]", album.title, album.artist, album.id);
    let mut meta = Vec::new();
    if let Some(rel) = album.release_label() {
        meta.push(rel);
    }
    if let Some(genre) = &album.genre {
        meta.push(genre.clone());
    }
    if album.traits.hi_res_lossless {
        meta.push("Hi-Res Lossless".into());
    } else if album.traits.lossless {
        meta.push("Lossless".into());
    }
    if album.traits.atmos {
        meta.push("Dolby Atmos".into());
    }
    if !meta.is_empty() {
        let _ = writeln!(out, "{}", meta.join(" · "));
    }
    if let Some(notes) = &album.editorial_notes
        && !notes.trim().is_empty()
    {
        let _ = writeln!(out, "\n{}", notes.trim());
    }
    out.push('\n');
    out.push_str(&format_tracks_human("Tracks", &album.tracks));
    out
}

pub fn format_playlist_detail_human(playlist: &Playlist) -> String {
    let mut out = String::new();
    if playlist.curator.is_empty() {
        let _ = writeln!(out, "{} [{}]", playlist.title, playlist.id);
    } else {
        let _ = writeln!(
            out,
            "{} — {} [{}]",
            playlist.title, playlist.curator, playlist.id
        );
    }
    if let Some(desc) = &playlist.description
        && !desc.trim().is_empty()
    {
        let _ = writeln!(out, "{}", desc.trim());
    }
    out.push('\n');
    out.push_str(&format_tracks_human("Tracks", &playlist.tracks));
    out
}

pub fn format_artist_detail_human(artist: &Artist) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "{} [{}]", artist.name, artist.id);
    let mut meta = Vec::new();
    if let Some(genre) = &artist.genre {
        meta.push(genre.clone());
    }
    if let Some(origin) = &artist.origin {
        meta.push(origin.clone());
    }
    if let Some(born) = &artist.born_or_formed {
        let prefix = if artist.is_group { "Formed" } else { "Born" };
        meta.push(format!("{prefix} {born}"));
    }
    if !meta.is_empty() {
        let _ = writeln!(out, "{}", meta.join(" · "));
    }
    if let Some(bio) = &artist.bio
        && !bio.trim().is_empty()
    {
        let _ = writeln!(out, "\n{}", bio.trim());
    }
    if !artist.top_songs.is_empty() {
        out.push('\n');
        out.push_str(&format_tracks_human("Top Songs", &artist.top_songs));
    }
    if !artist.albums.is_empty() {
        out.push('\n');
        out.push_str(&format_albums_human("Albums", &artist.albums));
    }
    out
}

pub fn format_lyrics_human(lyrics: &Lyrics) -> String {
    if lyrics.lines.is_empty() {
        return "No lyrics available.\n".to_string();
    }
    let mut out = String::new();
    for line in &lyrics.lines {
        if lyrics.synced && !line.text.is_empty() {
            let ts = format_duration_ms(line.start_ms);
            let _ = writeln!(out, "[{ts}] {}", line.text);
        } else {
            let _ = writeln!(out, "{}", line.text);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use lyra_mpris::{QualitySnapshot, RepeatMode};

    #[test]
    fn formats_durations_and_progress_bars() {
        assert_eq!(format_duration_ms(0), "0:00");
        assert_eq!(format_duration_ms(5_000), "0:05");
        assert_eq!(format_duration_ms(90_000), "1:30");
        assert_eq!(format_duration_ms(3_661_000), "1:01:01");

        assert_eq!(format_progress_bar(0, 100_000, 10), "[░░░░░░░░░░]");
        assert_eq!(format_progress_bar(50_000, 100_000, 10), "[█████░░░░░]");
        assert_eq!(format_progress_bar(100_000, 100_000, 10), "[██████████]");
        assert_eq!(format_progress_bar(150_000, 100_000, 10), "[██████████]");
        assert_eq!(format_progress_bar(50_000, 0, 10), "[░░░░░░░░░░]");
        assert_eq!(format_progress_bar(50_000, 100_000, 0), "");
    }

    #[test]
    fn truncates_and_pads_unicode_safely() {
        assert_eq!(truncate_text("hello", 10), "hello");
        assert_eq!(truncate_text("hello world", 5), "hell…");
        assert_eq!(truncate_text("Reykjavík", 5), "Reyk…");
        assert_eq!(truncate_text("abc", 1), "…");
        assert_eq!(truncate_text("abc", 0), "");

        assert_eq!(pad_column("hi", 5), "hi   ");
        assert_eq!(pad_column("abcdef", 4), "abc…");
    }

    #[test]
    fn formats_status_and_queue_human_output() {
        let status = ControlStatus {
            state: "Playing".into(),
            track_id: Some("1440935467".into()),
            title: Some("Nights".into()),
            artist: Some("Frank Ocean".into()),
            album: Some("Blonde".into()),
            position_ms: 90_000,
            duration_ms: 300_000,
            volume: 0.75,
            shuffle: true,
            repeat: RepeatMode::All,
            quality: Some(QualitySnapshot {
                label: "24-bit/192 kHz ALAC".into(),
                codec: "alac".into(),
                sample_rate: Some(192_000),
                bit_depth: Some(24),
                bitrate_kbps: None,
                channels: Some(2),
                spatial: false,
            }),
            can_next: true,
            can_prev: false,
        };
        let rendered = format_status_human(&status);
        assert!(rendered.contains("▶ Playing — Nights"));
        assert!(rendered.contains("Frank Ocean"));
        assert!(rendered.contains("Blonde"));
        assert!(rendered.contains("1:30 / 5:00"));
        assert!(rendered.contains("Vol 75%"));
        assert!(rendered.contains("Shuffle"));
        assert!(rendered.contains("Repeat all"));
        assert!(rendered.contains("24-bit/192 kHz ALAC"));

        let q = format_queue_human(&[
            QueueEntry {
                id: "1".into(),
                title: "First".into(),
                artist: "Artist A".into(),
                album: "Alb".into(),
                duration_ms: 180_000,
                current: true,
            },
            QueueEntry {
                id: "2".into(),
                title: "Second".into(),
                artist: "Artist B".into(),
                album: "Alb".into(),
                duration_ms: 210_000,
                current: false,
            },
        ]);
        assert!(q.contains("▶  1. First — Artist A (3:00) [1]"));
        assert!(q.contains("   2. Second — Artist B (3:30) [2]"));
        assert_eq!(format_queue_human(&[]), "Queue is empty.\n");
    }
}
