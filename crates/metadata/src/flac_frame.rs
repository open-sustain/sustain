// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! The length of a FLAC stream that does not state it.
//!
//! A FLAC file states its length in its STREAMINFO block, as a count of
//! samples. An encoder writing to a pipe cannot go back and fill it in, and
//! leaves it zero, which means unknown; lofty then reads the length as zero,
//! and the track has nothing to seek along. Every frame header carries the
//! frame's place in the stream, though, so the last frame tells the length:
//! [`audio_extent`] reads it. The frame is only trusted when the CRCs of
//! its header and of the whole frame check, the second ending at the end of
//! the stream.

use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::Path,
    time::Duration,
};

use crate::{AudioExtent, mpeg_frame::leading_id3v2_tags_len};

const STREAM_MARKER: &[u8; 4] = b"fLaC";
const BLOCK_HEADER_LEN: usize = 4;
const STREAM_INFO_TYPE: u8 = 0;
const STREAM_INFO_LEN: usize = 34;
/// The longest frame header: sync and codes (4 bytes), a 7-byte coded
/// number, a 2-byte block size, a 2-byte sample rate and the CRC-8.
const MAX_FRAME_HEADER_LEN: usize = 16;
/// The footer every frame ends with: the CRC-16 of the frame before it.
const FRAME_FOOTER_LEN: usize = 2;
/// How far before the end of the stream the last frame is looked for: the
/// largest frame there can be, 65,535 samples of eight 32-bit channels
/// stored verbatim, with room for its header. Real frames measure a few
/// kilobytes.
const LAST_FRAME_SEARCH_BYTES: u64 = 65_535 * 8 * 4 + 1024;
/// An ID3v1 tag some tools append after the stream.
const ID3V1_LEN: u64 = 128;

/// The extent of the FLAC stream in the file at `path`, measured from its
/// last frame, or `None` when the stream declares its length, which then
/// stands, or when the file cannot be read or its last frame found.
pub(crate) fn audio_extent(path: &Path) -> Option<AudioExtent> {
    audio_extent_of(&mut File::open(path).ok()?)
}

pub(super) fn audio_extent_of(file: &mut (impl Read + Seek)) -> Option<AudioExtent> {
    let tags_len = leading_id3v2_tags_len(file)?;
    file.seek(SeekFrom::Start(tags_len)).ok()?;
    let mut marker = [0; STREAM_MARKER.len()];
    file.read_exact(&mut marker).ok()?;
    if marker != *STREAM_MARKER {
        return None;
    }
    let stream_info = read_stream_info(file)?;
    if stream_info.total_samples != 0 || stream_info.sample_rate == 0 {
        return None;
    }
    let audio_start = file.stream_position().ok()?;
    let mut first_header = Vec::new();
    file.by_ref()
        .take(MAX_FRAME_HEADER_LEN as u64)
        .read_to_end(&mut first_header)
        .ok()?;
    let first_frame = FrameHeader::parse(&first_header)?;

    let file_len = file.seek(SeekFrom::End(0)).ok()?;
    let audio_end = if ends_with_id3v1(file, audio_start, file_len)? {
        file_len - ID3V1_LEN
    } else {
        file_len
    };
    let tail_start = audio_end
        .saturating_sub(LAST_FRAME_SEARCH_BYTES)
        .max(audio_start);
    file.seek(SeekFrom::Start(tail_start)).ok()?;
    let mut tail = Vec::new();
    file.by_ref()
        .take(audio_end - tail_start)
        .read_to_end(&mut tail)
        .ok()?;
    let last_frame = last_frame(&tail, first_frame.position.is_variable())?;

    let total_samples = match last_frame.position {
        FramePosition::Frame(number) => number
            .checked_mul(u64::from(first_frame.block_size))?
            .checked_add(u64::from(last_frame.block_size))?,
        FramePosition::Sample(number) => number.checked_add(u64::from(last_frame.block_size))?,
    };
    let sample_rate = u64::from(stream_info.sample_rate);
    let duration = Duration::from_secs(total_samples / sample_rate)
        + Duration::from_nanos((total_samples % sample_rate) * 1_000_000_000 / sample_rate);
    let audio_bits = u128::from(audio_end - audio_start) * 8;
    let bitrate_kbps =
        audio_bits * u128::from(sample_rate) / u128::from(total_samples.max(1)) / 1000;
    Some(AudioExtent {
        duration,
        measured_bitrate_kbps: u32::try_from(bitrate_kbps).ok(),
    })
}

struct StreamInfo {
    sample_rate: u32,
    total_samples: u64,
}

/// Reads the metadata blocks up to the first frame, returning what
/// STREAMINFO says; leaves `file` at the first frame.
fn read_stream_info(file: &mut (impl Read + Seek)) -> Option<StreamInfo> {
    let mut stream_info = None;
    loop {
        let mut header = [0; BLOCK_HEADER_LEN];
        file.read_exact(&mut header).ok()?;
        let is_last = header[0] & 0x80 != 0;
        let block_type = header[0] & 0x7F;
        let len = u32::from_be_bytes([0, header[1], header[2], header[3]]);
        if block_type == STREAM_INFO_TYPE {
            if len as usize != STREAM_INFO_LEN {
                return None;
            }
            let mut body = [0; STREAM_INFO_LEN];
            file.read_exact(&mut body).ok()?;
            // After the block and frame sizes (10 bytes): the sample rate
            // (20 bits), the channels (3), the sample width (5) and the
            // sample count (36).
            let packed = u64::from_be_bytes(body[10..18].try_into().ok()?);
            stream_info = Some(StreamInfo {
                sample_rate: (packed >> 44) as u32,
                total_samples: packed & 0xF_FFFF_FFFF,
            });
        } else {
            file.seek(SeekFrom::Current(i64::from(len))).ok()?;
        }
        if is_last {
            return stream_info;
        }
    }
}

/// Whether an ID3v1 tag follows the stream, which begins at `audio_start`
/// in a file of `file_len` bytes.
fn ends_with_id3v1(file: &mut (impl Read + Seek), audio_start: u64, file_len: u64) -> Option<bool> {
    if file_len < audio_start + ID3V1_LEN {
        return Some(false);
    }
    file.seek(SeekFrom::Start(file_len - ID3V1_LEN)).ok()?;
    let mut marker = [0; 3];
    file.read_exact(&mut marker).ok()?;
    Some(marker == *b"TAG")
}

/// The header of the frame `tail`, the end of a stream, ends with: the
/// last one there whose header and whole-frame CRCs check, the frame
/// running to the end of `tail`. Its blocking strategy must be the
/// stream's, `variable` for a stream whose frames vary in size.
fn last_frame(tail: &[u8], variable: bool) -> Option<FrameHeader> {
    let footer_at = tail.len().checked_sub(FRAME_FOOTER_LEN)?;
    let footer = u16::from_be_bytes([tail[footer_at], tail[footer_at + 1]]);
    (0..footer_at).rev().find_map(|offset| {
        let header = FrameHeader::parse(&tail[offset..])?;
        (header.position.is_variable() == variable && crc16(&tail[offset..footer_at]) == footer)
            .then_some(header)
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FramePosition {
    /// A stream of fixed-size frames numbers them.
    Frame(u64),
    /// A stream whose frames vary in size gives each one's first sample.
    Sample(u64),
}

impl FramePosition {
    fn is_variable(self) -> bool {
        matches!(self, Self::Sample(_))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FrameHeader {
    position: FramePosition,
    block_size: u32,
}

impl FrameHeader {
    /// The frame header `bytes` begins with, if they begin with one whose
    /// CRC-8 checks.
    fn parse(bytes: &[u8]) -> Option<Self> {
        let [0xFF, sync @ (0xF8 | 0xF9), codes, layout, ..] = *bytes else {
            return None;
        };
        let variable = sync == 0xF9;
        let block_size_code = codes >> 4;
        let sample_rate_code = codes & 0x0F;
        let channels_code = layout >> 4;
        let sample_width_code = (layout >> 1) & 0x07;
        if block_size_code == 0
            || sample_rate_code == 0x0F
            || channels_code > 0b1010
            || sample_width_code == 0b011
            || layout & 0x01 != 0
        {
            return None;
        }
        let mut at = 4;
        let number = coded_number(bytes, &mut at)?;
        let block_size = match block_size_code {
            1 => 192,
            2..=5 => 576 << (block_size_code - 2),
            6 => u32::from(*bytes.get(at)?) + 1,
            7 => u32::from(u16::from_be_bytes([*bytes.get(at)?, *bytes.get(at + 1)?])) + 1,
            _ => 256 << (block_size_code - 8),
        };
        at += match block_size_code {
            6 => 1,
            7 => 2,
            _ => 0,
        };
        at += match sample_rate_code {
            12 => 1,
            13 | 14 => 2,
            _ => 0,
        };
        if crc8(bytes.get(..at)?) != *bytes.get(at)? {
            return None;
        }
        Some(Self {
            position: if variable {
                FramePosition::Sample(number)
            } else {
                FramePosition::Frame(number)
            },
            block_size,
        })
    }
}

/// The number coded the way UTF-8 codes a character, up to 36 bits in up
/// to seven bytes, at `at` in `bytes`; advances `at` past it.
fn coded_number(bytes: &[u8], at: &mut usize) -> Option<u64> {
    let first = *bytes.get(*at)?;
    // The leading ones count the bytes; the bits after them begin the
    // number.
    let (continuation_count, leading_bits) = match first.leading_ones() {
        0 => (0, first),
        ones @ 2..=7 => (ones as usize - 1, first & (0x7F >> ones)),
        _ => return None,
    };
    let mut number = u64::from(leading_bits);
    for index in 1..=continuation_count {
        let byte = *bytes.get(*at + index)?;
        if byte & 0xC0 != 0x80 {
            return None;
        }
        number = number << 6 | u64::from(byte & 0x3F);
    }
    *at += 1 + continuation_count;
    Some(number)
}

fn crc8(bytes: &[u8]) -> u8 {
    bytes.iter().fold(0, |crc, &byte| {
        (0..8).fold(crc ^ byte, |crc, _| {
            if crc & 0x80 != 0 {
                crc << 1 ^ 0x07
            } else {
                crc << 1
            }
        })
    })
}

fn crc16(bytes: &[u8]) -> u16 {
    bytes.iter().fold(0, |crc, &byte| {
        (0..8).fold(crc ^ u16::from(byte) << 8, |crc, _| {
            if crc & 0x8000 != 0 {
                crc << 1 ^ 0x8005
            } else {
                crc << 1
            }
        })
    })
}

#[cfg(test)]
#[path = "flac_frame_tests.rs"]
mod tests;
