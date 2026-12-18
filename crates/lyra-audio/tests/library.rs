//! Plain files from the user's own library.

use lyra_audio::Decoder;
use std::{path::PathBuf, time::Duration};

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

fn decode(name: &str, start: Duration) -> (u32, Vec<i32>) {
    let mut decoder = Decoder::open_at(fixture(name), start).unwrap();
    let rate = decoder.format().rate;
    let mut out = Vec::new();
    while let Some(block) = decoder.next_block().unwrap() {
        out.extend_from_slice(block);
    }
    (rate, out)
}

#[test]
fn mono_mp3_plays_as_stereo() {
    let (rate, samples) = decode("mono.mp3", Duration::ZERO);
    assert_eq!(rate, 44_100);
    let secs = samples.len() as f64 / 2.0 / f64::from(rate);
    assert!((2.9..3.2).contains(&secs), "{secs} s");
    assert!(samples.as_chunks::<2>().0.iter().all(|f| f[0] == f[1]));
    assert!(samples.iter().any(|s| s.unsigned_abs() > 1 << 24));
}

#[test]
fn a_seek_starts_on_the_exact_frame() {
    let (rate, whole) = decode("44100-16.m4a", Duration::ZERO);
    let frames = whole.len() / 2;
    let at = Duration::from_secs_f64(frames as f64 / f64::from(rate) * 0.6);
    let (_, rest) = decode("44100-16.m4a", at);
    let skipped = (at.as_secs_f64() * f64::from(rate)).round() as usize;
    assert!(rest.len().abs_diff(whole.len() - skipped * 2) <= 4);
    // Lossless, so the tail must be the same samples.
    assert_eq!(&whole[whole.len() - rest.len()..], &rest[..]);
}

#[test]
fn an_mp3_seek_drops_the_time_before_it() {
    let (rate, whole) = decode("mono.mp3", Duration::ZERO);
    let (_, rest) = decode("mono.mp3", Duration::from_secs(2));
    let dropped = (whole.len() - rest.len()) as f64 / 2.0 / f64::from(rate);
    assert!((1.9..2.1).contains(&dropped), "{dropped} s");
}
