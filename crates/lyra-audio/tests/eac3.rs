//! E-AC-3 / Dolby Atmos decoder tests over raw E-AC-3 access units.
//! Fixture: ffmpeg 5.1 E-AC-3 48 kHz 448 kbps (0.5 s, six distinct tones on FL/FR/FC/LFE/SL/SR).

use lyra_audio::{ChannelLayout, Decoder, Format, PacketSource};
use std::{collections::VecDeque, time::Duration};

const FIXTURE: &[u8] = include_bytes!("fixtures/eac3-51-48000.eac3");
/// Matches the fixture: 448 kbps, num_ind_sub=0, fscod=0 (48 kHz), bsid=16, acmod=7, lfeon=1.
const DEC3_51_48K: [u8; 5] = [0x0e, 0x00, 0x20, 0x0f, 0x00];

struct RawEac3Packets {
    packets: VecDeque<Vec<u8>>,
    discard: u64,
}

impl RawEac3Packets {
    fn open(discard: u64) -> Self {
        let frames = openjoc_eac3::index_syncframes(FIXTURE).unwrap();
        let units = openjoc_eac3::group_access_units(&frames).unwrap();
        let packets = units
            .into_iter()
            .map(|u| {
                let start = frames[u.first_frame].offset;
                let last = frames[u.first_frame + u.frame_count - 1];
                let end = last.offset + last.header.frame_size;
                FIXTURE[start..end].to_vec()
            })
            .collect();
        Self { packets, discard }
    }
}

impl PacketSource for RawEac3Packets {
    fn next_packet(&mut self) -> Result<Option<Vec<u8>>, Box<dyn std::error::Error + Send + Sync>> {
        Ok(self.packets.pop_front())
    }

    fn discard_frames(&self) -> u64 {
        self.discard
    }
}

fn decode_all(layout: ChannelLayout, discard: u64) -> (Format, Vec<i32>) {
    let mut decoder = Decoder::eac3(
        &DEC3_51_48K,
        layout,
        Box::new(RawEac3Packets::open(discard)),
    )
    .unwrap();
    let format = decoder.format();
    let mut out = Vec::new();
    while let Some(block) = decoder.next_pcm().unwrap() {
        assert_eq!(block.rate, format.rate);
        assert_eq!(block.channels, format.channels);
        assert!(
            block
                .samples
                .len()
                .is_multiple_of(usize::from(block.channels))
        );
        out.extend_from_slice(block.samples);
    }
    (format, out)
}

#[test]
fn eac3_decodes_to_stereo_51_and_71() {
    let (fmt2, pcm2) = decode_all(ChannelLayout::Stereo, 0);
    assert_eq!(
        fmt2,
        Format {
            codec: "atmos",
            rate: 48_000,
            channels: 2,
        }
    );
    let frames2 = pcm2.len() / 2;
    assert_eq!(frames2, 16 * 1536, "16 6-block access units");
    let peak2 = pcm2.iter().map(|s| s.unsigned_abs()).max().unwrap();
    assert!(
        f64::from(peak2) / 2f64.powi(31) > 0.15,
        "stereo downmix should carry signal, got peak {peak2}"
    );

    let (fmt6, pcm6) = decode_all(ChannelLayout::Surround51, 0);
    assert_eq!(
        fmt6,
        Format {
            codec: "atmos",
            rate: 48_000,
            channels: 6,
        }
    );
    assert_eq!(pcm6.len() / 6, frames2);
    // All 6 discrete channels carry signal in the 5.1 fixture.
    for ch in 0..6 {
        let peak = pcm6
            .iter()
            .skip(ch)
            .step_by(6)
            .map(|s| s.unsigned_abs())
            .max()
            .unwrap();
        assert!(
            f64::from(peak) / 2f64.powi(31) > 0.05,
            "channel {ch} is unexpectedly silent (peak {peak})"
        );
    }

    let (fmt8, pcm8) = decode_all(ChannelLayout::Surround71, 0);
    assert_eq!(
        fmt8,
        Format {
            codec: "atmos",
            rate: 48_000,
            channels: 8,
        }
    );
    assert_eq!(pcm8.len() / 8, frames2);

    // Non-JOC E-AC-3 falls back cleanly to stereo when Binaural is requested.
    let (fmt_bin, pcm_bin) = decode_all(ChannelLayout::Binaural, 0);
    assert_eq!(fmt_bin, fmt2);
    assert_eq!(pcm_bin, pcm2);
}

#[test]
fn eac3_discard_frames_trims_exact_multichannel_frames() {
    let (_, full) = decode_all(ChannelLayout::Surround51, 0);
    for discard in [0u64, 1, 1536, 2000] {
        let (_, trimmed) = decode_all(ChannelLayout::Surround51, discard);
        assert_eq!(trimmed, full[discard as usize * 6..], "discard={discard}");
    }
    let (_, empty) = decode_all(ChannelLayout::Stereo, u64::MAX);
    assert!(empty.is_empty());
}

#[test]
fn eac3_handoff_changes_channels_and_rate_cleanly() {
    let mut decoder = Decoder::eac3(
        &DEC3_51_48K,
        ChannelLayout::Surround51,
        Box::new(RawEac3Packets::open(0)),
    )
    .unwrap();
    let handoff = decoder.handoff();
    let first = decoder.next_pcm().unwrap().unwrap();
    assert_eq!((first.rate, first.channels), (48_000, 6));

    // Hand off to a 2ch stereo decoder at the same timeline.
    let stereo = Decoder::eac3(
        &DEC3_51_48K,
        ChannelLayout::Stereo,
        Box::new(RawEac3Packets::open(0)),
    )
    .unwrap();
    handoff.offer(stereo, Duration::ZERO);

    let switched = decoder.next_pcm().unwrap().unwrap();
    assert_eq!((switched.rate, switched.channels), (48_000, 2));
    assert_eq!(handoff.switches(), 1);
}

#[test]
fn eac3_rejects_corrupt_packet() {
    struct Corrupt;
    impl PacketSource for Corrupt {
        fn next_packet(
            &mut self,
        ) -> Result<Option<Vec<u8>>, Box<dyn std::error::Error + Send + Sync>> {
            Ok(Some(vec![0xde, 0xad, 0xbe, 0xef]))
        }
    }
    let mut decoder =
        Decoder::eac3(&DEC3_51_48K, ChannelLayout::Stereo, Box::new(Corrupt)).unwrap();
    assert!(decoder.next_pcm().is_err());
}
