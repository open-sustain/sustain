// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

use std::{io::Cursor, time::Duration};

use super::{FramePosition, audio_extent_of, coded_number, crc8, crc16};

const SAMPLE_RATE: u64 = 44_100;
const BLOCK_SIZE: u32 = 4608;

/// `number` coded the way a frame header codes its position.
fn coded(number: u64) -> Vec<u8> {
    if number < 0x80 {
        return vec![number as u8];
    }
    let len = (2..=7u32)
        .find(|&len| number < 1 << ((7 - len) + 6 * (len - 1)))
        .expect("a number of at most 36 bits");
    let continuations =
        (1..len).map(|index| 0x80 | (number >> (6 * (len - 1 - index))) as u8 & 0x3F);
    std::iter::once((0xFF << (8 - len)) as u8 | (number >> (6 * (len - 1))) as u8)
        .chain(continuations)
        .collect()
}

/// A stereo 16-bit 44.1 kHz frame at `position` holding `block_size`
/// samples, its subframes `payload_len` zero bytes.
fn frame(position: FramePosition, block_size: u32, payload_len: usize) -> Vec<u8> {
    let (sync, number) = match position {
        FramePosition::Frame(number) => (0xF8, number),
        FramePosition::Sample(number) => (0xF9, number),
    };
    // Block size 4608 has a code of its own; any other is spelled out in
    // 16 bits. Sample rate code 9 is 44.1 kHz.
    let block_size_code = if block_size == BLOCK_SIZE { 5 } else { 7 };
    let mut bytes = vec![0xFF, sync, block_size_code << 4 | 9, 0b0001_1000];
    bytes.extend(coded(number));
    if block_size_code == 7 {
        bytes.extend((block_size as u16 - 1).to_be_bytes());
    }
    bytes.push(crc8(&bytes));
    bytes.resize(bytes.len() + payload_len, 0);
    bytes.extend(crc16(&bytes).to_be_bytes());
    bytes
}

/// A FLAC stream of `frames` whose STREAMINFO declares `total_samples`,
/// zero meaning unknown, followed by a padding block.
fn stream(total_samples: u64, frames: &[Vec<u8>]) -> Vec<u8> {
    let mut bytes = b"fLaC".to_vec();
    bytes.extend([0x00, 0, 0, 34]);
    bytes.extend((BLOCK_SIZE as u16).to_be_bytes());
    bytes.extend((BLOCK_SIZE as u16).to_be_bytes());
    bytes.extend([0; 6]);
    // Two channels of 16 bits.
    bytes.extend((SAMPLE_RATE << 44 | 1 << 41 | 15 << 36 | total_samples).to_be_bytes());
    bytes.extend([0; 16]);
    bytes.extend([0x81, 0, 0, 10]);
    bytes.extend([0; 10]);
    bytes.extend(frames.concat());
    bytes
}

fn fixed_frames() -> Vec<Vec<u8>> {
    vec![
        frame(FramePosition::Frame(0), BLOCK_SIZE, 300),
        frame(FramePosition::Frame(1), BLOCK_SIZE, 300),
        frame(FramePosition::Frame(2), 1000, 100),
    ]
}

/// How long the frames of [`fixed_frames`] play: two full blocks and a
/// last one of 1000 samples.
fn fixed_frames_duration() -> Duration {
    let samples = 2 * u64::from(BLOCK_SIZE) + 1000;
    Duration::from_secs(samples / SAMPLE_RATE)
        + Duration::from_nanos(samples % SAMPLE_RATE * 1_000_000_000 / SAMPLE_RATE)
}

fn duration_of(bytes: Vec<u8>) -> Option<Duration> {
    audio_extent_of(&mut Cursor::new(bytes)).map(|extent| extent.duration)
}

#[test]
fn an_undeclared_length_is_read_from_the_last_frame_s_number() {
    let frames = fixed_frames();
    let audio_len = frames.concat().len() as u64;
    let extent = audio_extent_of(&mut Cursor::new(stream(0, &frames))).expect("a length");

    assert_eq!(extent.duration, fixed_frames_duration());
    let samples = 2 * u64::from(BLOCK_SIZE) + 1000;
    assert_eq!(
        extent.measured_bitrate_kbps,
        Some((audio_len * 8 * SAMPLE_RATE / samples / 1000) as u32)
    );
}

#[test]
fn an_undeclared_length_is_read_from_the_last_frame_s_first_sample() {
    let frames = [
        frame(FramePosition::Sample(0), BLOCK_SIZE, 300),
        frame(
            FramePosition::Sample(u64::from(BLOCK_SIZE)),
            BLOCK_SIZE,
            300,
        ),
        frame(FramePosition::Sample(2 * u64::from(BLOCK_SIZE)), 1000, 100),
    ];

    assert_eq!(
        duration_of(stream(0, &frames)),
        Some(fixed_frames_duration())
    );
}

#[test]
fn a_declared_length_stands() {
    assert_eq!(duration_of(stream(10_216, &fixed_frames())), None);
}

#[test]
fn tags_around_the_stream_are_left_out() {
    let mut tagged = b"ID3\x04\x00\x00\x00\x00\x00\x05".to_vec();
    tagged.extend([0; 5]);
    tagged.extend(stream(0, &fixed_frames()));
    tagged.extend(b"TAG");
    tagged.resize(tagged.len() + 125, b' ');

    assert_eq!(duration_of(tagged), Some(fixed_frames_duration()));
}

#[test]
fn a_stream_cut_short_has_no_length_to_tell() {
    let mut cut = stream(0, &fixed_frames());
    cut.truncate(cut.len() - 40);

    assert_eq!(duration_of(cut), None);
}

#[test]
fn a_file_that_is_not_flac_has_no_length_to_tell() {
    assert_eq!(duration_of(vec![0xFF, 0xFB, 0x90, 0x00, 0, 0, 0, 0]), None);
}

#[test]
fn positions_are_read_up_to_thirty_six_bits() {
    for number in [0, 0x7F, 0x80, 0x7FF, 0x800, 0xFFFF, 0x1_0000, (1 << 36) - 1] {
        let mut at = 0;
        assert_eq!(coded_number(&coded(number), &mut at), Some(number));
        assert_eq!(at, coded(number).len());
    }
}
