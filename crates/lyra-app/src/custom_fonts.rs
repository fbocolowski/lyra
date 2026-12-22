//! Bounded, safe loading of user-supplied font files (`.ttf`, `.otf`, `.ttc`) from
//! `~/.config/lyra/fonts/` for custom lyrics typography.

use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

/// Maximum number of custom font files loaded per scan.
pub const MAX_FONT_FILES: usize = 32;
/// Maximum accepted file size per font file (16 MiB).
pub const MAX_FONT_BYTES: u64 = 16 * 1024 * 1024;

/// Default directory where users can drop `.ttf`, `.otf`, or `.ttc` font files.
pub fn fonts_dir() -> Option<PathBuf> {
    dirs::config_dir().map(|d| d.join("lyra").join("fonts"))
}

/// Ensures `dir` exists with owner-only (`0700`) permissions on Unix.
pub fn ensure_fonts_dir(dir: &Path) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

fn is_supported_font_ext(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| {
            ext.eq_ignore_ascii_case("ttf")
                || ext.eq_ignore_ascii_case("otf")
                || ext.eq_ignore_ascii_case("ttc")
        })
}

/// Scans `dir` for regular `.ttf`, `.otf`, and `.ttc` font files (ignoring symlinks,
/// empty files, and files exceeding [`MAX_FONT_BYTES`]), capped at [`MAX_FONT_FILES`].
///
/// Returns `(loaded_files, skipped_count)` sorted deterministically by file name.
pub fn read_custom_font_files(dir: &Path) -> (Vec<(String, Vec<u8>)>, usize) {
    let Ok(entries) = fs::read_dir(dir) else {
        return (Vec::new(), 0);
    };
    let mut paths: Vec<PathBuf> = entries
        .filter_map(|e| e.ok().map(|entry| entry.path()))
        .collect();
    paths.sort();

    let mut loaded = Vec::new();
    let mut skipped = 0usize;
    for path in paths {
        if !is_supported_font_ext(&path) {
            continue;
        }
        if loaded.len() >= MAX_FONT_FILES {
            skipped += 1;
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(&path) else {
            skipped += 1;
            continue;
        };
        if meta.file_type().is_symlink() || !meta.is_file() {
            skipped += 1;
            continue;
        }
        if meta.len() == 0 || meta.len() > MAX_FONT_BYTES {
            skipped += 1;
            continue;
        }
        let Ok(file) = File::open(&path) else {
            skipped += 1;
            continue;
        };
        let mut buf = Vec::with_capacity((meta.len() as usize).min(256 * 1024));
        if file.take(MAX_FONT_BYTES + 1).read_to_end(&mut buf).is_err()
            || buf.is_empty()
            || (buf.len() as u64) > MAX_FONT_BYTES
        {
            skipped += 1;
            continue;
        }
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("font")
            .to_string();
        loaded.push((name, buf));
    }
    (loaded, skipped)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_regular_font_extensions_and_skips_empty_non_fonts_and_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a.ttf"), b"fake-ttf-bytes").unwrap();
        fs::write(dir.path().join("b.OTF"), b"fake-otf-bytes").unwrap();
        fs::write(dir.path().join("c.ttc"), b"fake-ttc-bytes").unwrap();
        fs::write(dir.path().join("empty.ttf"), b"").unwrap();
        fs::write(dir.path().join("notes.txt"), b"ignored").unwrap();

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(dir.path().join("a.ttf"), dir.path().join("link.ttf"))
                .unwrap();
        }

        let (loaded, skipped) = read_custom_font_files(dir.path());
        let names: Vec<&str> = loaded.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, vec!["a.ttf", "b.OTF", "c.ttc"]);
        #[cfg(unix)]
        assert_eq!(skipped, 2); // empty.ttf + link.ttf
        #[cfg(not(unix))]
        assert_eq!(skipped, 1);
    }

    #[test]
    fn respects_max_font_files_cap() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..(MAX_FONT_FILES + 4) {
            fs::write(dir.path().join(format!("font-{i:03}.ttf")), b"data").unwrap();
        }
        let (loaded, skipped) = read_custom_font_files(dir.path());
        assert_eq!(loaded.len(), MAX_FONT_FILES);
        assert_eq!(skipped, 4);
    }
}
