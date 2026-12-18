use lyra_audio::{Decoder, Format};
use std::path::Path;

fn verify(rate: u32, bits: u32) {
    // Two different ramps, including the most negative and most positive
    // sample. The last ALAC packet is intentionally short (33 frames).
    let path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("tests/fixtures/{rate}-{bits}.m4a"));
    let mut decoder = Decoder::open(path).unwrap();
    assert_eq!(
        decoder.format(),
        Format {
            codec: "alac",
            rate,
            channels: 2,
        }
    );
    let mut i = 0;
    let amp = 1_i32 << (bits - 1);
    while let Some(block) = decoder.next_block().unwrap() {
        assert!(block.len().is_multiple_of(2));
        for &frame in block.as_chunks::<2>().0 {
            let left = (i * 253) % (2 * amp) - amp;
            let right = amp - 1 - (i * 17) % (2 * amp);
            assert_eq!(
                frame,
                [left << (32 - bits), right << (32 - bits)],
                "frame {i}"
            );
            i += 1;
        }
    }
    assert_eq!(i, 4129);
}

#[test]
fn cd_quality_is_sample_exact() {
    verify(44100, 16);
}

#[test]
fn hi_res_is_sample_exact() {
    verify(192000, 24);
}

#[test]
fn reject_non_audio_without_opening_pipewire() {
    assert!(Decoder::open(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml")).is_err());
}
