//! What Apple Music measured in a song, for AutoMix. Times are seconds from the start of the song.

/// Seconds between two values of [`SongAnalysis::loudness`].
pub const LOUDNESS_STEP: f64 = 0.5;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SongAnalysis {
    /// Apple lets AutoMix blend this song. It says no for songs that must not be cut into.
    pub mixable: bool,
    pub duration: f64,
    pub beats: Vec<f64>,
    /// The first beat of every bar.
    pub bars: Vec<f64>,
    /// The bars that start a phrase or a section.
    pub phrases: Vec<f64>,
    /// Where someone clearly sings.
    pub vocals: Vec<(f64, f64)>,
    /// Loudness in dB every [`LOUDNESS_STEP`] seconds.
    pub loudness: Vec<f32>,
    /// Where the song fades out, when it does.
    pub fade_out: Option<(f64, f64)>,
    pub key_start: Option<MusicalKey>,
    pub key_end: Option<MusicalKey>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MusicalKey {
    /// Semitones above C.
    pub tonic: u8,
    pub minor: bool,
}

impl MusicalKey {
    /// `tonic` as Apple writes it, such as `"F#"` or `"Bb"`.
    pub fn parse(tonic: &str, mode: &str) -> Option<Self> {
        let mut chars = tonic.chars();
        let natural: i8 = match chars.next()?.to_ascii_uppercase() {
            'C' => 0,
            'D' => 2,
            'E' => 4,
            'F' => 5,
            'G' => 7,
            'A' => 9,
            'B' => 11,
            _ => return None,
        };
        let shift = match chars.as_str() {
            "" => 0,
            "#" | "♯" => 1,
            "b" | "♭" => -1,
            _ => return None,
        };
        Some(Self {
            tonic: (natural + shift).rem_euclid(12) as u8,
            minor: match mode {
                "minor" => true,
                "major" => false,
                _ => return None,
            },
        })
    }

    /// Whether two songs in these keys sound right on top of each other: the same key, its
    /// relative major or minor, or one a fifth away.
    pub fn fits(self, other: Self) -> bool {
        // Place on the circle of fifths, where a minor key sits with its relative major.
        let place = |k: Self| {
            let major = if k.minor { k.tonic + 3 } else { k.tonic };
            (major as i32 * 7).rem_euclid(12)
        };
        let apart = (place(self) - place(other)).rem_euclid(12);
        let apart = apart.min(12 - apart);
        apart == 0 || (apart == 1 && self.minor == other.minor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(tonic: &str, mode: &str) -> MusicalKey {
        MusicalKey::parse(tonic, mode).unwrap()
    }

    #[test]
    fn reads_the_names_apple_uses() {
        assert_eq!(key("Eb", "minor").tonic, 3);
        assert_eq!(key("F#", "major").tonic, 6);
        assert_eq!(key("Cb", "major").tonic, 11);
        assert_eq!(MusicalKey::parse("H", "major"), None);
        assert_eq!(MusicalKey::parse("C", ""), None);
    }

    #[test]
    fn neighbours_on_the_circle_of_fifths_fit() {
        assert!(key("C", "major").fits(key("A", "minor")));
        assert!(key("C", "major").fits(key("G", "major")));
        assert!(key("C", "minor").fits(key("F", "minor")));
        assert!(!key("C", "major").fits(key("F#", "major")));
        assert!(!key("C", "minor").fits(key("Eb", "minor")));
        assert!(!key("C", "major").fits(key("C", "minor")));
    }
}
