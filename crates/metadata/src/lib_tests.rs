// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
    time::Duration,
};

use lofty::{
    config::WriteOptions,
    id3::v2::Id3v2Tag,
    prelude::{Accessor, AudioFile, TaggedFileExt},
    tag::{ItemKey, Tag, TagExt, TagType},
};
use sustain_domain::{Bpm, FieldChange, MetadataChange, MusicalKey, TrackMetadata};

use super::read::parse_flag;
use super::walk::{StdWalkFilesystem, WalkFilesystem};
use super::{
    AudioFormat, InitialTagRead, InitialTags, LibraryScanner, LoftyMetadataService,
    MalformedTagError, MetadataError, MetadataRepair, MetadataResult, MetadataService, Rating,
    ScanFingerprint, SourceVersion, TagWrite, atomic_write_via_rename, audio_format_from_path,
    hash_file_content,
};
use sustain_domain::TrackRelativePath;

#[test]
fn detects_supported_audio_formats_case_insensitively() {
    assert_eq!(
        audio_format_from_path(Path::new("/music/a.MP3")),
        Ok(AudioFormat::Mp3)
    );
    assert_eq!(
        audio_format_from_path(Path::new("/music/a.ogg")),
        Ok(AudioFormat::Ogg)
    );
    assert_eq!(
        audio_format_from_path(Path::new("/music/a.OPUS")),
        Ok(AudioFormat::Ogg)
    );
    assert_eq!(
        audio_format_from_path(Path::new("/music/a.flac")),
        Ok(AudioFormat::Flac)
    );
    assert_eq!(
        audio_format_from_path(Path::new("/music/a.m4a")),
        Ok(AudioFormat::Mp4)
    );
    assert_eq!(
        audio_format_from_path(Path::new("/music/a.mp4")),
        Ok(AudioFormat::Mp4)
    );
    assert_eq!(
        audio_format_from_path(Path::new("/music/a.WAV")),
        Ok(AudioFormat::Wav)
    );
    assert_eq!(
        audio_format_from_path(Path::new("/music/a.AIF")),
        Ok(AudioFormat::Aiff)
    );
    assert_eq!(
        audio_format_from_path(Path::new("/music/a.aiff")),
        Ok(AudioFormat::Aiff)
    );
    assert_eq!(
        audio_format_from_path(Path::new("/music/a.aifc")),
        Ok(AudioFormat::Aiff)
    );
}

#[test]
fn rejects_unsupported_audio_formats() {
    assert_eq!(
        audio_format_from_path(Path::new("/music/a.wma")),
        Err(MetadataError::UnsupportedAudioFormat)
    );
    assert_eq!(
        audio_format_from_path(Path::new("/music/no-extension")),
        Err(MetadataError::UnsupportedAudioFormat)
    );
}

#[test]
fn parse_flag_accepts_yes_no_case_insensitively() {
    assert_eq!(parse_flag("YES"), Some(true));
    assert_eq!(parse_flag("Yes"), Some(true));
    assert_eq!(parse_flag("NO"), Some(false));
    assert_eq!(parse_flag("No"), Some(false));
}

/// Every editable field set, then cleared, through the public writer on a
/// real file of each container, and read back through the public reader.
/// Building a `Tag` by hand would skip the writer's own field dispatch.
#[test]
fn every_editable_field_is_written_and_cleared_on_disk_in_every_container() {
    let root = unique_test_directory();
    fs::create_dir_all(&root).expect("create test directory");
    let analysis_testdata = Path::new(env!("CARGO_MANIFEST_DIR")).join("../analysis/testdata");
    let mut mp3 = dump_id3v2(Tag::new(TagType::Id3v2));
    mp3.extend_from_slice(&mpeg_audio_frames(4));
    fs::write(root.join("edit.mp3"), mp3).expect("write MP3");
    fs::write(
        root.join("edit.aiff"),
        pcm_aiff(AiffForm::Aiff, 44_100, 16, 64, &[]),
    )
    .expect("write AIFF");
    let metadata_testdata = Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata");
    for fixture in [
        analysis_testdata.join("sine.flac"),
        analysis_testdata.join("sine-aac.m4a"),
        metadata_testdata.join("sine.wav"),
        metadata_testdata.join("sine.ogg"),
        metadata_testdata.join("sine.opus"),
    ] {
        let extension = fixture.extension().expect("fixture extension");
        fs::copy(&fixture, root.join("edit").with_extension(extension)).expect("copy fixture");
    }

    for name in [
        "edit.mp3",
        "edit.aiff",
        "edit.wav",
        "edit.flac",
        "edit.ogg",
        "edit.opus",
        "edit.m4a",
    ] {
        let path = root.join(name);
        LoftyMetadataService
            .write_tags(
                &path,
                TagWrite {
                    metadata: every_field(true),
                    ..TagWrite::default()
                },
            )
            .unwrap_or_else(|error| unreachable!("write {name}: {error:?}"));
        let written = LoftyMetadataService
            .read_persisted_tags(&path)
            .unwrap_or_else(|error| unreachable!("read {name}: {error:?}"))
            .metadata;
        assert_eq!(
            editable_fields(&written),
            editable_fields(&every_field_metadata()),
            "{name}"
        );

        LoftyMetadataService
            .write_tags(
                &path,
                TagWrite {
                    metadata: every_field(false),
                    ..TagWrite::default()
                },
            )
            .unwrap_or_else(|error| unreachable!("clear {name}: {error:?}"));
        let cleared = LoftyMetadataService
            .read_persisted_tags(&path)
            .unwrap_or_else(|error| unreachable!("read {name}: {error:?}"))
            .metadata;
        assert_eq!(
            editable_fields(&cleared),
            editable_fields(&TrackMetadata::default()),
            "{name}"
        );
    }
    fs::remove_dir_all(root).expect("remove test directory");
}

/// A value for every editable field, representable in every container
/// (whole-beat BPM for ID3v2 and MP4).
fn every_field_metadata() -> TrackMetadata {
    TrackMetadata {
        title: Some("Title".to_owned()),
        artist: Some("Artist".to_owned()),
        album: Some("Album".to_owned()),
        album_artist: Some("Album Artist".to_owned()),
        composer: Some("Composer".to_owned()),
        grouping: Some("Grouping".to_owned()),
        genre: Some("Genre".to_owned()),
        track_number: Some(3),
        track_total: Some(12),
        disc_number: Some(2),
        disc_total: Some(3),
        year: Some(1999),
        compilation: Some(true),
        bpm: Bpm::from_whole(127),
        key: Some(MusicalKey::EbMinor),
        comments: Some("Comment".to_owned()),
        lyrics: Some("Lyrics".to_owned()),
        title_sort: Some("Title Sort".to_owned()),
        artist_sort: Some("Artist Sort".to_owned()),
        album_sort: Some("Album Sort".to_owned()),
        album_artist_sort: Some("Album Artist Sort".to_owned()),
        composer_sort: Some("Composer Sort".to_owned()),
        ..TrackMetadata::default()
    }
}

/// A change that sets every editable field to its value from
/// [`every_field_metadata`], or clears every one.
fn every_field(set: bool) -> MetadataChange {
    fn field_change<T>(set: bool, value: Option<T>) -> FieldChange<T> {
        match value {
            Some(value) if set => FieldChange::Set(value),
            _ => FieldChange::Clear,
        }
    }
    let values = every_field_metadata();
    MetadataChange {
        title: field_change(set, values.title),
        artist: field_change(set, values.artist),
        album: field_change(set, values.album),
        album_artist: field_change(set, values.album_artist),
        composer: field_change(set, values.composer),
        grouping: field_change(set, values.grouping),
        genre: field_change(set, values.genre),
        track_number: field_change(set, values.track_number),
        track_total: field_change(set, values.track_total),
        disc_number: field_change(set, values.disc_number),
        disc_total: field_change(set, values.disc_total),
        year: field_change(set, values.year),
        compilation: field_change(set, values.compilation),
        bpm: field_change(set, values.bpm),
        key: field_change(set, values.key),
        comments: field_change(set, values.comments),
        lyrics: field_change(set, values.lyrics),
        title_sort: field_change(set, values.title_sort),
        artist_sort: field_change(set, values.artist_sort),
        album_sort: field_change(set, values.album_sort),
        album_artist_sort: field_change(set, values.album_artist_sort),
        composer_sort: field_change(set, values.composer_sort),
    }
}

/// The editable fields of `metadata`, in `MetadataChange` order.
fn editable_fields(metadata: &TrackMetadata) -> Vec<String> {
    vec![
        format!("title {:?}", metadata.title),
        format!("artist {:?}", metadata.artist),
        format!("album {:?}", metadata.album),
        format!("album_artist {:?}", metadata.album_artist),
        format!("composer {:?}", metadata.composer),
        format!("grouping {:?}", metadata.grouping),
        format!("genre {:?}", metadata.genre),
        format!("track_number {:?}", metadata.track_number),
        format!("track_total {:?}", metadata.track_total),
        format!("disc_number {:?}", metadata.disc_number),
        format!("disc_total {:?}", metadata.disc_total),
        format!("year {:?}", metadata.year),
        format!("compilation {:?}", metadata.compilation),
        format!("bpm {:?}", metadata.bpm),
        format!("key {:?}", metadata.key),
        format!("comments {:?}", metadata.comments),
        format!("lyrics {:?}", metadata.lyrics),
        format!("title_sort {:?}", metadata.title_sort),
        format!("artist_sort {:?}", metadata.artist_sort),
        format!("album_sort {:?}", metadata.album_sort),
        format!("album_artist_sort {:?}", metadata.album_artist_sort),
        format!("composer_sort {:?}", metadata.composer_sort),
    ]
}

#[test]
fn write_metadata_writes_sort_order_fields() {
    let root = unique_test_directory();
    fs::create_dir_all(&root).expect("create test directory");
    let path = root.join("sort-fields.mp3");
    let mut bytes = dump_id3v2(Tag::new(TagType::Id3v2));
    bytes.extend_from_slice(&mpeg_audio_frames(4));
    fs::write(&path, bytes).expect("write fixture");

    LoftyMetadataService
        .write_tags(
            &path,
            TagWrite {
                metadata: MetadataChange {
                    title_sort: FieldChange::Set("Title Sort".to_owned()),
                    artist_sort: FieldChange::Set("Artist Sort".to_owned()),
                    album_sort: FieldChange::Set("Album Sort".to_owned()),
                    album_artist_sort: FieldChange::Set("Album Artist Sort".to_owned()),
                    composer_sort: FieldChange::Set("Composer Sort".to_owned()),
                    ..MetadataChange::default()
                },
                ..TagWrite::default()
            },
        )
        .expect("write sort fields");

    let tags = LoftyMetadataService
        .read_persisted_tags(&path)
        .expect("re-read written tags");
    assert_eq!(tags.metadata.title_sort.as_deref(), Some("Title Sort"));
    assert_eq!(tags.metadata.artist_sort.as_deref(), Some("Artist Sort"));
    assert_eq!(tags.metadata.album_sort.as_deref(), Some("Album Sort"));
    assert_eq!(
        tags.metadata.album_artist_sort.as_deref(),
        Some("Album Artist Sort")
    );
    assert_eq!(
        tags.metadata.composer_sort.as_deref(),
        Some("Composer Sort")
    );

    fs::remove_dir_all(root).expect("remove test directory");
}

#[test]
fn write_metadata_blank_text_clears_existing_fields() {
    let root = unique_test_directory();
    fs::create_dir_all(&root).expect("create test directory");
    let path = root.join("blank-text-clears.mp3");
    let mut tag = Tag::new(TagType::Id3v2);
    tag.insert_text(ItemKey::ContentGroup, "Old group".to_owned());
    tag.insert_text(ItemKey::Comment, "Old comment".to_owned());
    let mut bytes = dump_id3v2(tag);
    bytes.extend_from_slice(&mpeg_audio_frames(4));
    fs::write(&path, bytes).expect("write fixture");

    LoftyMetadataService
        .write_tags(
            &path,
            TagWrite {
                metadata: MetadataChange {
                    grouping: FieldChange::Set(String::new()),
                    comments: FieldChange::Set(" \n\t".to_owned()),
                    ..MetadataChange::default()
                },
                ..TagWrite::default()
            },
        )
        .expect("write blank fields");

    let tags = LoftyMetadataService
        .read_persisted_tags(&path)
        .expect("re-read written tags");
    assert_eq!(tags.metadata.grouping, None);
    assert_eq!(tags.metadata.comments, None);

    fs::remove_dir_all(root).expect("remove test directory");
}

#[test]
fn read_initial_tags_reports_the_sample_width_of_pcm_and_none_for_lossy_audio() {
    let root = unique_test_directory();
    fs::create_dir_all(&root).expect("create test directory");
    let wav = root.join("hi-res.wav");
    fs::write(&wav, pcm_wav(96_000, 24, 960)).expect("write wav fixture");
    let mp3 = root.join("lossy.mp3");
    fs::write(&mp3, mpeg_audio_frames(4)).expect("write mp3 fixture");

    let wav_metadata = LoftyMetadataService
        .read_initial_tags(&wav)
        .expect("read wav")
        .metadata;
    assert_eq!(wav_metadata.bit_depth, Some(24));
    assert_eq!(wav_metadata.sample_rate_hz, Some(96_000));
    let mp3_metadata = LoftyMetadataService
        .read_initial_tags(&mp3)
        .expect("read mp3")
        .metadata;
    assert_eq!(mp3_metadata.bit_depth, None);

    fs::remove_dir_all(root).expect("remove test directory");
}

/// A mono PCM WAV of `frames` silent samples.
fn pcm_wav(sample_rate: u32, bits_per_sample: u16, frames: u32) -> Vec<u8> {
    let block_align = bits_per_sample / 8;
    let data_len = frames * u32::from(block_align);
    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36 + data_len).to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    bytes.extend_from_slice(&16_u32.to_le_bytes());
    bytes.extend_from_slice(&1_u16.to_le_bytes()); // PCM
    bytes.extend_from_slice(&1_u16.to_le_bytes()); // mono
    bytes.extend_from_slice(&sample_rate.to_le_bytes());
    bytes.extend_from_slice(&(sample_rate * u32::from(block_align)).to_le_bytes());
    bytes.extend_from_slice(&block_align.to_le_bytes());
    bytes.extend_from_slice(&bits_per_sample.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&data_len.to_le_bytes());
    bytes.resize(bytes.len() + data_len as usize, 0);
    bytes
}

#[test]
fn read_initial_tags_reports_the_audio_properties_of_aiff_and_aiff_c() {
    let root = unique_test_directory();
    fs::create_dir_all(&root).expect("create test directory");
    let aiff = root.join("hi-res.aiff");
    fs::write(&aiff, pcm_aiff(AiffForm::Aiff, 96_000, 24, 960, &[])).expect("write aiff");
    let aifc = root.join("little-endian.aifc");
    fs::write(&aifc, pcm_aiff(AiffForm::AifcSowt, 44_100, 16, 441, &[])).expect("write aifc");

    let aiff_metadata = LoftyMetadataService
        .read_initial_tags(&aiff)
        .expect("read aiff")
        .metadata;
    assert_eq!(aiff_metadata.bit_depth, Some(24));
    assert_eq!(aiff_metadata.sample_rate_hz, Some(96_000));
    let aifc_metadata = LoftyMetadataService
        .read_initial_tags(&aifc)
        .expect("read aifc")
        .metadata;
    assert_eq!(aifc_metadata.bit_depth, Some(16));
    assert_eq!(aifc_metadata.sample_rate_hz, Some(44_100));

    fs::remove_dir_all(root).expect("remove test directory");
}

/// A header whose sample width reads as 0 leaves the width unknown, so
/// the track can still be added: the library holds no width of 0.
#[test]
fn read_initial_tags_reads_a_zero_sample_width_as_unknown() {
    let root = unique_test_directory();
    fs::create_dir_all(&root).expect("create test directory");
    let aiff = root.join("wrapped-width.aiff");
    fs::write(&aiff, pcm_aiff(AiffForm::Aiff, 44_100, 256, 1, &[])).expect("write aiff");

    let metadata = LoftyMetadataService
        .read_initial_tags(&aiff)
        .expect("read aiff")
        .metadata;
    assert_eq!(metadata.bit_depth, None);
    assert_eq!(metadata.sample_rate_hz, Some(44_100));

    fs::remove_dir_all(root).expect("remove test directory");
}

#[test]
fn read_initial_tags_falls_back_to_aiff_text_chunks_without_an_id3_chunk() {
    let root = unique_test_directory();
    fs::create_dir_all(&root).expect("create test directory");
    let path = root.join("text-chunks.aiff");
    let chunks = [
        (*b"NAME", b"Chunk Title".to_vec()),
        (*b"AUTH", b"Chunk Artist".to_vec()),
    ];
    fs::write(&path, pcm_aiff(AiffForm::Aiff, 44_100, 16, 441, &chunks)).expect("write aiff");

    let metadata = LoftyMetadataService
        .read_initial_tags(&path)
        .expect("read aiff")
        .metadata;
    assert_eq!(metadata.title.as_deref(), Some("Chunk Title"));
    assert_eq!(metadata.artist.as_deref(), Some("Chunk Artist"));

    fs::remove_dir_all(root).expect("remove test directory");
}

#[test]
fn aiff_edits_mirror_into_an_id3_chunk_and_leave_the_audio_and_text_chunks_alone() {
    let root = unique_test_directory();
    fs::create_dir_all(&root).expect("create test directory");
    for (name, form) in [
        ("edited.aiff", AiffForm::Aiff),
        ("edited.aifc", AiffForm::AifcSowt),
    ] {
        let path = root.join(name);
        // A `COMT` comment carries a timestamp and a marker link that
        // lofty's generic tag conversion drops; only an untouched chunk
        // keeps them.
        let chunks = [
            (*b"ANNO", b"Another tool's note".to_vec()),
            (*b"COMT", aiff_comments_chunk(0x7C25_B080, 3, "Drop here")),
        ];
        let original = pcm_aiff(form, 44_100, 16, 441, &chunks);
        fs::write(&path, &original).expect("write aiff");

        LoftyMetadataService
            .write_tags(
                &path,
                TagWrite {
                    metadata: MetadataChange {
                        title: FieldChange::Set("Edited Title".to_owned()),
                        artist: FieldChange::Set("Edited Artist".to_owned()),
                        ..MetadataChange::default()
                    },
                    ..TagWrite::default()
                },
            )
            .expect("write metadata");
        LoftyMetadataService
            .write_tags(
                &path,
                TagWrite {
                    rating: Some(Rating::new(4).expect("valid rating")),
                    ..TagWrite::default()
                },
            )
            .expect("write rating");
        LoftyMetadataService
            .write_tags(
                &path,
                TagWrite {
                    artwork: FieldChange::Set(tiny_png()),
                    ..TagWrite::default()
                },
            )
            .expect("write artwork");

        let tags = LoftyMetadataService
            .read_persisted_tags(&path)
            .expect("re-read written tags");
        assert_eq!(
            tags.metadata.title.as_deref(),
            Some("Edited Title"),
            "{name}"
        );
        assert_eq!(
            tags.metadata.artist.as_deref(),
            Some("Edited Artist"),
            "{name}"
        );
        assert_eq!(tags.rating, Rating::new(4).expect("valid rating"), "{name}");
        assert_eq!(
            LoftyMetadataService.read_artwork(&path),
            Ok(Some(tiny_png())),
            "{name}"
        );

        let written = fs::read(&path).expect("read written file");
        assert_eq!(
            aiff_chunk(&written, *b"SSND"),
            aiff_chunk(&original, *b"SSND"),
            "{name}: audio untouched"
        );
        for id in [*b"ANNO", *b"COMT"] {
            assert_eq!(
                aiff_chunk(&written, id),
                aiff_chunk(&original, id),
                "{name}: foreign {} chunk untouched",
                String::from_utf8_lossy(&id)
            );
        }
        assert!(
            aiff_chunk(&written, *b"ID3 ").is_some(),
            "{name}: ID3 chunk"
        );
    }

    fs::remove_dir_all(root).expect("remove test directory");
}

#[test]
fn aiff_write_rating_preserves_popm_counter_when_clearing_rating() {
    let root = unique_test_directory();
    fs::create_dir_all(&root).expect("create test directory");
    let path = root.join("cleared.aiff");
    let id3 = id3v2_3_tag(&popm_frame("other-player@example.com", 196, 23));
    fs::write(
        &path,
        pcm_aiff(AiffForm::Aiff, 44_100, 16, 441, &[(*b"ID3 ", id3)]),
    )
    .expect("write fixture");

    LoftyMetadataService
        .write_tags(
            &path,
            TagWrite {
                rating: Some(Rating::unrated()),
                ..TagWrite::default()
            },
        )
        .expect("clear rating");

    let popm = raw_popm(&path).expect("POPM counter frame survives");
    assert_eq!(popm.email, "other-player@example.com");
    assert_eq!(popm.rating, 0);
    assert_eq!(popm.play_counter, 23);
    let written = fs::read(&path).expect("read written file");
    assert!(aiff_chunk(&written, *b"SSND").is_some(), "still an AIFF");

    fs::remove_dir_all(root).expect("remove test directory");
}

#[derive(Clone, Copy)]
enum AiffForm {
    /// A plain `AIFF` form: big-endian PCM.
    Aiff,
    /// An `AIFC` form carrying little-endian PCM (`sowt`), as FFmpeg and
    /// macOS write AIFF-C.
    AifcSowt,
}

/// A mono PCM AIFF of `frames` silent samples, followed by `extra_chunks`.
fn pcm_aiff(
    form: AiffForm,
    sample_rate: u32,
    bits_per_sample: u16,
    frames: u32,
    extra_chunks: &[([u8; 4], Vec<u8>)],
) -> Vec<u8> {
    let mut common = Vec::new();
    common.extend_from_slice(&1_u16.to_be_bytes()); // mono
    common.extend_from_slice(&frames.to_be_bytes());
    common.extend_from_slice(&bits_per_sample.to_be_bytes());
    common.extend_from_slice(&ieee_extended(sample_rate));
    let mut body = Vec::new();
    match form {
        AiffForm::Aiff => body.extend_from_slice(b"AIFF"),
        AiffForm::AifcSowt => {
            body.extend_from_slice(b"AIFC");
            push_aiff_chunk(&mut body, *b"FVER", &0xA280_5140_u32.to_be_bytes());
            common.extend_from_slice(b"sowt");
            common.extend_from_slice(&[0, 0]); // empty compression name, padded
        }
    }
    push_aiff_chunk(&mut body, *b"COMM", &common);
    let data_len = frames as usize * usize::from(bits_per_sample / 8);
    let mut sound = vec![0; 8]; // offset and block size
    sound.resize(8 + data_len, 0);
    push_aiff_chunk(&mut body, *b"SSND", &sound);
    for (id, data) in extra_chunks {
        push_aiff_chunk(&mut body, *id, data);
    }
    let mut bytes = b"FORM".to_vec();
    bytes.extend_from_slice(&(body.len() as u32).to_be_bytes());
    bytes.extend_from_slice(&body);
    bytes
}

/// A `COMT` chunk holding one comment linked to marker `marker_id`.
fn aiff_comments_chunk(timestamp: u32, marker_id: u16, text: &str) -> Vec<u8> {
    let mut chunk = 1_u16.to_be_bytes().to_vec();
    chunk.extend_from_slice(&timestamp.to_be_bytes());
    chunk.extend_from_slice(&marker_id.to_be_bytes());
    chunk.extend_from_slice(&(text.len() as u16).to_be_bytes());
    chunk.extend_from_slice(text.as_bytes());
    if text.len() % 2 == 1 {
        chunk.push(0);
    }
    chunk
}

fn push_aiff_chunk(bytes: &mut Vec<u8>, id: [u8; 4], data: &[u8]) {
    bytes.extend_from_slice(&id);
    bytes.extend_from_slice(&(data.len() as u32).to_be_bytes());
    bytes.extend_from_slice(data);
    if data.len() % 2 == 1 {
        bytes.push(0);
    }
}

/// The first `id` chunk's data in an AIFF `FORM`.
fn aiff_chunk(bytes: &[u8], id: [u8; 4]) -> Option<&[u8]> {
    let mut offset = 12;
    while let Some(header) = bytes.get(offset..offset + 8) {
        let size = u32::from_be_bytes(header[4..8].try_into().ok()?) as usize;
        let data = bytes.get(offset + 8..offset + 8 + size)?;
        if header[..4] == id {
            return Some(data);
        }
        offset += 8 + size + size % 2;
    }
    None
}

/// `value` as the 80-bit IEEE 754 extended float AIFF stores its sample
/// rate in.
fn ieee_extended(value: u32) -> [u8; 10] {
    assert!(value > 0, "a sample rate is positive");
    let shift = value.leading_zeros();
    let exponent = 16_383 + 31 - shift as u16;
    let mantissa = u64::from(value) << (32 + shift);
    let mut bytes = [0; 10];
    bytes[..2].copy_from_slice(&exponent.to_be_bytes());
    bytes[2..].copy_from_slice(&mantissa.to_be_bytes());
    bytes
}

#[test]
fn read_initial_tags_generates_missing_article_sort_fields() {
    let root = unique_test_directory();
    fs::create_dir_all(&root).expect("create test directory");
    let path = root.join("generated-sort-fields.mp3");
    let mut tag = Tag::new(TagType::Id3v2);
    tag.insert_text(ItemKey::TrackTitle, "The Song".to_owned());
    tag.insert_text(ItemKey::TrackArtist, "The Artist".to_owned());
    tag.insert_text(ItemKey::AlbumTitle, "A Record".to_owned());
    let mut bytes = dump_id3v2(tag);
    bytes.extend_from_slice(&mpeg_audio_frames(4));
    fs::write(&path, bytes).expect("write fixture");

    let initial = LoftyMetadataService
        .read_initial_tags(&path)
        .expect("read initial tags");
    assert_eq!(initial.metadata.title_sort.as_deref(), Some("Song (The)"));
    assert_eq!(
        initial.metadata.artist_sort.as_deref(),
        Some("Artist (The)")
    );
    assert_eq!(initial.metadata.album_sort.as_deref(), Some("Record (A)"));

    let exact = LoftyMetadataService
        .read_persisted_tags(&path)
        .expect("read exact tags");
    assert_eq!(exact.metadata.title_sort, None);
    assert_eq!(exact.metadata.artist_sort, None);
    assert_eq!(exact.metadata.album_sort, None);

    fs::remove_dir_all(root).expect("remove test directory");
}

#[test]
fn read_tags_normalizes_empty_text_fields_before_backfilling() {
    let root = unique_test_directory();
    fs::create_dir_all(&root).expect("create test directory");
    let path = root.join("blank-title.mp3");
    let mut tag = Tag::new(TagType::Id3v2);
    tag.insert_text(ItemKey::TrackTitle, " \n\t".to_owned());
    tag.insert_text(ItemKey::TrackArtist, "  Artist  ".to_owned());
    tag.insert_text(ItemKey::ContentGroup, String::new());
    tag.insert_text(ItemKey::Comment, "\r".to_owned());
    let mut bytes = dump_id3v2(tag);
    bytes.extend_from_slice(&mpeg_audio_frames(4));
    fs::write(&path, bytes).expect("write fixture");

    let initial = LoftyMetadataService
        .read_initial_tags(&path)
        .expect("read initial tags");
    assert_eq!(initial.metadata.title.as_deref(), Some("blank-title"));
    assert_eq!(initial.metadata.artist.as_deref(), Some("  Artist  "));
    assert_eq!(initial.metadata.grouping, None);
    assert_eq!(initial.metadata.comments, None);

    let exact = LoftyMetadataService
        .read_persisted_tags(&path)
        .expect("read exact tags");
    assert_eq!(exact.metadata.title, None);
    assert_eq!(exact.metadata.artist.as_deref(), Some("  Artist  "));
    assert_eq!(exact.metadata.grouping, None);
    assert_eq!(exact.metadata.comments, None);

    fs::remove_dir_all(root).expect("remove test directory");
}

#[test]
fn read_tags_parses_key_notations_and_drops_text_that_is_not_a_key() {
    let root = unique_test_directory();
    fs::create_dir_all(&root).expect("create test directory");
    for (name, text, key) in [
        ("camelot.mp3", "8A", Some(MusicalKey::AMinor)),
        ("spelled.mp3", "F# min", Some(MusicalKey::FsMinor)),
        ("junk.mp3", "www.RnB4U.in", None),
    ] {
        let path = root.join(name);
        let mut tag = Tag::new(TagType::Id3v2);
        tag.insert_text(ItemKey::InitialKey, text.to_owned());
        let mut bytes = dump_id3v2(tag);
        bytes.extend_from_slice(&mpeg_audio_frames(4));
        fs::write(&path, bytes).expect("write fixture");

        let initial = LoftyMetadataService
            .read_initial_tags(&path)
            .expect("read initial tags");
        assert_eq!(initial.metadata.key, key, "{text:?}");
    }

    fs::remove_dir_all(root).expect("remove test directory");
}

#[test]
fn write_metadata_writes_the_key_short_code() {
    let root = unique_test_directory();
    fs::create_dir_all(&root).expect("create test directory");
    let path = root.join("key.mp3");
    let mut bytes = dump_id3v2(Tag::new(TagType::Id3v2));
    bytes.extend_from_slice(&mpeg_audio_frames(4));
    fs::write(&path, bytes).expect("write fixture");

    LoftyMetadataService
        .write_tags(
            &path,
            TagWrite {
                metadata: MetadataChange {
                    key: FieldChange::Set(MusicalKey::EbMinor),
                    ..MetadataChange::default()
                },
                ..TagWrite::default()
            },
        )
        .expect("write key");

    let tagged = lofty::read_from_path(&path).expect("re-read file");
    let tag = tagged.primary_tag().expect("tag");
    assert_eq!(tag.get_string(ItemKey::InitialKey), Some("Ebm"));

    fs::remove_dir_all(root).expect("remove test directory");
}

#[test]
fn write_rating_preserves_popm_counter_when_setting_rating() {
    let root = unique_test_directory();
    fs::create_dir_all(&root).expect("create test directory");
    let path = root.join("rated.mp3");
    fs::write(&path, mp3_with_popm("other-player@example.com", 64, 23)).expect("write fixture");

    LoftyMetadataService
        .write_tags(
            &path,
            TagWrite {
                rating: Some(Rating::new(4).expect("valid rating")),
                ..TagWrite::default()
            },
        )
        .expect("write rating");

    let popm = raw_popm(&path).expect("POPM frame survives");
    assert_eq!(popm.play_counter, 23);

    fs::remove_dir_all(root).expect("remove test directory");
}

/// Metadata, rating, and cover written together all land, and the rating
/// still keeps another player's POPM play counter.
#[test]
fn one_tag_write_lands_metadata_rating_and_cover_together() {
    let root = unique_test_directory();
    fs::create_dir_all(&root).expect("create test directory");
    let path = root.join("combined.mp3");
    fs::write(&path, mp3_with_popm("other-player@example.com", 64, 23)).expect("write fixture");
    let rating = Rating::new(4).expect("valid rating");

    LoftyMetadataService
        .write_tags(
            &path,
            TagWrite {
                metadata: MetadataChange {
                    title: FieldChange::Set("Combined".to_owned()),
                    ..MetadataChange::default()
                },
                rating: Some(rating),
                artwork: FieldChange::Set(tiny_png()),
            },
        )
        .expect("write tags");

    let written = LoftyMetadataService
        .read_persisted_tags(&path)
        .expect("read back");
    assert_eq!(written.metadata.title.as_deref(), Some("Combined"));
    assert_eq!(written.rating, rating);
    assert_eq!(
        LoftyMetadataService
            .read_artwork(&path)
            .expect("read cover"),
        Some(tiny_png())
    );
    assert_eq!(
        raw_popm(&path).expect("POPM frame survives").play_counter,
        23
    );

    fs::remove_dir_all(root).expect("remove test directory");
}

#[test]
fn write_rating_preserves_popm_counter_when_clearing_rating() {
    let root = unique_test_directory();
    fs::create_dir_all(&root).expect("create test directory");
    let path = root.join("cleared.mp3");
    fs::write(&path, mp3_with_popm("other-player@example.com", 196, 23)).expect("write fixture");

    LoftyMetadataService
        .write_tags(
            &path,
            TagWrite {
                rating: Some(Rating::unrated()),
                ..TagWrite::default()
            },
        )
        .expect("clear rating");

    let popm = raw_popm(&path).expect("POPM counter frame survives");
    assert_eq!(popm.email, "other-player@example.com");
    assert_eq!(popm.rating, 0);
    assert_eq!(popm.play_counter, 23);
    // The counter kept, the file still reads back as unrated.
    assert_eq!(
        LoftyMetadataService
            .read_persisted_tags(&path)
            .expect("read back")
            .rating,
        Rating::unrated()
    );

    fs::remove_dir_all(root).expect("remove test directory");
}

/// Serializes `tag` as ID3v2 exactly as the save path would, returning the
/// frame bytes. Panics if serialization fails, which is the very failure
/// #193 is about — so a malformed-language tag must be repaired first.
fn dump_id3v2(tag: Tag) -> Vec<u8> {
    let mut bytes = Vec::new();
    Id3v2Tag::from(tag)
        .dump_to(&mut bytes, WriteOptions::default())
        .expect("ID3v2 tag serializes");
    bytes
}

#[test]
fn a_constant_bitrate_mp3_without_a_frame_count_reads_its_exact_length() {
    // 128 kbps at 44.1 kHz is 417.96 bytes a frame: an encoder pads one
    // frame in about 25 to keep the rate exact.
    const FRAMES: u64 = 50_000;
    let stream_len = |frames: u64| frames * 144 * 128_000 / 44_100;
    let mut bytes = Vec::new();
    for index in 0..FRAMES {
        let frame_len = (stream_len(index + 1) - stream_len(index)) as usize;
        let padding = if frame_len == 418 { 0x02 } else { 0x00 };
        let mut frame = vec![0xFF, 0xFB, 0x90 | padding, 0x00];
        frame.resize(frame_len, 0x00);
        bytes.extend_from_slice(&frame);
    }
    let root = unique_test_directory();
    fs::create_dir_all(&root).expect("create test directory");
    let path = root.join("constant bitrate.mp3");
    fs::write(&path, bytes).expect("write fixture");

    let read = LoftyMetadataService
        .read_initial_tags(&path)
        .expect("read the file");

    let length = Duration::from_nanos(FRAMES * 1152 * 1_000_000_000 / 44_100);
    let duration = read.metadata.duration.expect("a duration");
    assert!(
        duration.abs_diff(length) < Duration::from_millis(30),
        "{duration:?} for {length:?}"
    );
    assert_eq!(read.metadata.bitrate_kbps, Some(128));
    let _ = fs::remove_dir_all(root);
}

#[test]
fn initial_tag_read_recovers_and_repairs_bad_id3v2_timestamp() {
    let root = unique_test_directory();
    fs::create_dir_all(&root).expect("create test directory");
    let path = root.join("bad timestamp.mp3");
    fs::write(
        &path,
        mp3_with_id3v2_4_frames(&[
            id3v2_4_text_frame("TIT2", "Good Title"),
            id3v2_4_text_frame("TDRC", "20XX"),
        ]),
    )
    .expect("write fixture");

    let read = LoftyMetadataService
        .read_initial_tags_with_diagnostics(&path)
        .expect("recover malformed timestamp");
    assert_eq!(
        read.repair,
        Some(MetadataRepair::MalformedTag(
            MalformedTagError::BadTimestamp
        ))
    );
    assert_eq!(read.tags.metadata.title.as_deref(), Some("bad timestamp"));
    assert!(read.tags.metadata.duration.is_some());

    assert_eq!(
        LoftyMetadataService.repair_malformed_tags(&path, read.repair.expect("repair diagnostic")),
        Ok(true)
    );
    let repaired = LoftyMetadataService
        .read_initial_tags_with_diagnostics(&path)
        .expect("read repaired file");
    assert_eq!(repaired.repair, None);
    assert_eq!(repaired.tags.metadata.title.as_deref(), Some("Good Title"));

    fs::remove_dir_all(root).expect("remove test directory");
}

#[test]
fn repairing_a_bad_timestamp_keeps_the_valid_ones() {
    let root = unique_test_directory();
    fs::create_dir_all(&root).expect("create test directory");
    let path = root.join("mixed dates.mp3");
    fs::write(
        &path,
        mp3_with_id3v2_4_frames(&[
            id3v2_4_text_frame("TIT2", "Real Title"),
            id3v2_4_text_frame("TDRC", "2001-03-04"),
            id3v2_4_text_frame("TDOR", "20XX"),
        ]),
    )
    .expect("write fixture");

    assert_eq!(
        LoftyMetadataService.repair_malformed_tags(
            &path,
            MetadataRepair::MalformedTag(MalformedTagError::BadTimestamp)
        ),
        Ok(true)
    );
    let repaired = LoftyMetadataService
        .read_initial_tags_with_diagnostics(&path)
        .expect("read repaired file");
    assert_eq!(repaired.repair, None);
    assert_eq!(repaired.tags.metadata.title.as_deref(), Some("Real Title"));
    assert_eq!(repaired.tags.metadata.year, Some(2001));

    fs::remove_dir_all(root).expect("remove test directory");
}

#[test]
fn repair_never_drops_a_chapter_for_a_bad_date_inside_it() {
    let root = unique_test_directory();
    fs::create_dir_all(&root).expect("create test directory");
    let path = root.join("chapters.mp3");
    let mut chapter = b"ch0\0".to_vec();
    for boundary in [0_u32, 1_000, u32::MAX, u32::MAX] {
        chapter.extend_from_slice(&boundary.to_be_bytes());
    }
    chapter.extend_from_slice(&id3v2_4_text_frame("TIT2", "Intro"));
    chapter.extend_from_slice(&id3v2_4_text_frame("TDOR", "20XX"));
    let original = mp3_with_id3v2_4_frames(&[
        id3v2_4_text_frame("TIT2", "Real Title"),
        id3v2_4_frame("CHAP", &chapter),
    ]);
    fs::write(&path, &original).expect("write fixture");
    let read = LoftyMetadataService
        .read_initial_tags_with_diagnostics(&path)
        .expect("fallback read");
    assert_eq!(
        read.repair,
        Some(MetadataRepair::MalformedTag(
            MalformedTagError::BadTimestamp
        ))
    );

    let pass = LoftyMetadataService.repair_diagnosed_malformations(&path, read);

    assert!(!pass.file_changed);
    assert!(pass.read.repair.is_some());
    assert_eq!(fs::read(&path).expect("read fixture"), original);

    fs::remove_dir_all(root).expect("remove test directory");
}

#[test]
fn initial_tag_read_recovers_and_repairs_invalid_utf8_text_frame() {
    let root = unique_test_directory();
    fs::create_dir_all(&root).expect("create test directory");
    let path = root.join("bad utf8.mp3");
    let mut composer = vec![0x03]; // UTF-8
    composer.extend_from_slice(b"Bad \xff byte");
    fs::write(
        &path,
        mp3_with_id3v2_4_frames(&[
            id3v2_4_text_frame("TIT2", "Real Title"),
            id3v2_4_frame("TCOM", &composer),
        ]),
    )
    .expect("write fixture");

    let read = LoftyMetadataService
        .read_initial_tags_with_diagnostics(&path)
        .expect("recover malformed text");
    assert_eq!(
        read.repair,
        Some(MetadataRepair::MalformedTag(MalformedTagError::TextDecode))
    );
    assert_eq!(
        LoftyMetadataService.repair_malformed_tags(&path, read.repair.expect("diagnostic")),
        Ok(true)
    );
    let repaired = LoftyMetadataService
        .read_initial_tags_with_diagnostics(&path)
        .expect("read repaired file");
    assert_eq!(repaired.repair, None);
    assert_eq!(repaired.tags.metadata.title.as_deref(), Some("Real Title"));

    fs::remove_dir_all(root).expect("remove test directory");
}

#[test]
fn initial_tag_read_recovers_and_repairs_bad_utf16_text_frame() {
    let root = unique_test_directory();
    fs::create_dir_all(&root).expect("create test directory");
    let path = root.join("bad utf16.mp3");
    fs::write(
        &path,
        mp3_with_id3v2_3_frames(&[
            id3v2_3_frame("TIT2", &[0x01, 0xff]),
            id3v2_3_text_frame("TPE1", "Preserved Artist"),
        ]),
    )
    .expect("write fixture");

    let read = LoftyMetadataService
        .read_initial_tags_with_diagnostics(&path)
        .expect("recover malformed utf16");
    assert_eq!(
        read.repair,
        Some(MetadataRepair::MalformedTag(MalformedTagError::TextDecode))
    );
    assert_eq!(read.tags.metadata.title.as_deref(), Some("bad utf16"));
    assert_eq!(read.tags.metadata.artist, None);

    assert_eq!(
        LoftyMetadataService.repair_malformed_tags(&path, read.repair.expect("repair diagnostic")),
        Ok(true)
    );
    let repaired = LoftyMetadataService
        .read_initial_tags_with_diagnostics(&path)
        .expect("read repaired file");
    assert_eq!(repaired.repair, None);
    assert_eq!(repaired.tags.metadata.title.as_deref(), Some("bad utf16"));
    assert_eq!(
        repaired.tags.metadata.artist.as_deref(),
        Some("Preserved Artist")
    );

    fs::remove_dir_all(root).expect("remove test directory");
}

#[test]
fn initial_tag_read_reports_supported_container_extension_mismatch() {
    let root = unique_test_directory();
    fs::create_dir_all(&root).expect("create test directory");
    let path = root.join("wrong.flac");
    fs::write(
        &path,
        mp3_with_id3v2_3_frames(&[id3v2_3_text_frame("TIT2", "Title")]),
    )
    .expect("write fixture");

    assert_eq!(
        LoftyMetadataService.read_initial_tags_with_diagnostics(&path),
        Err(MetadataError::ContainerFormatMismatch {
            expected: AudioFormat::Flac,
            detected: AudioFormat::Mp3,
        })
    );

    fs::remove_dir_all(root).expect("remove test directory");
}

#[test]
fn initial_tag_read_reports_aiff_content_behind_another_extension() {
    let root = unique_test_directory();
    fs::create_dir_all(&root).expect("create test directory");
    let path = root.join("wrong.flac");
    fs::write(&path, pcm_aiff(AiffForm::Aiff, 44_100, 16, 441, &[])).expect("write fixture");

    assert_eq!(
        LoftyMetadataService.read_initial_tags_with_diagnostics(&path),
        Err(MetadataError::ContainerFormatMismatch {
            expected: AudioFormat::Flac,
            detected: AudioFormat::Aiff,
        })
    );

    fs::remove_dir_all(root).expect("remove test directory");
}

pub(crate) fn id3v2_3_text_frame(id: &str, text: &str) -> Vec<u8> {
    let mut content = vec![0x00];
    content.extend_from_slice(text.as_bytes());
    id3v2_3_frame(id, &content)
}

pub(crate) fn id3v2_3_frame(id: &str, content: &[u8]) -> Vec<u8> {
    let mut frame = Vec::new();
    frame.extend_from_slice(id.as_bytes());
    frame.extend_from_slice(&(content.len() as u32).to_be_bytes());
    frame.extend_from_slice(&[0x00, 0x00]);
    frame.extend_from_slice(content);
    frame
}

pub(crate) fn mp3_with_id3v2_3_frames(frames: &[Vec<u8>]) -> Vec<u8> {
    let body = frames.concat();
    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"ID3");
    bytes.extend_from_slice(&[0x03, 0x00, 0x00]);
    bytes.extend_from_slice(&synchsafe_size(body.len() as u32));
    bytes.extend_from_slice(&body);
    bytes.extend_from_slice(&mpeg_audio_frames(2));
    bytes
}

pub(crate) fn id3v2_4_text_frame(id: &str, text: &str) -> Vec<u8> {
    let mut content = vec![0x00];
    content.extend_from_slice(text.as_bytes());
    id3v2_4_frame(id, &content)
}

pub(crate) fn id3v2_4_frame(id: &str, content: &[u8]) -> Vec<u8> {
    let mut frame = Vec::new();
    frame.extend_from_slice(id.as_bytes());
    frame.extend_from_slice(&synchsafe_size(content.len() as u32));
    frame.extend_from_slice(&[0x00, 0x00]);
    frame.extend_from_slice(content);
    frame
}

pub(crate) fn mp3_with_id3v2_4_frames(frames: &[Vec<u8>]) -> Vec<u8> {
    let body = frames.concat();
    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"ID3");
    bytes.extend_from_slice(&[0x04, 0x00, 0x00]);
    bytes.extend_from_slice(&synchsafe_size(body.len() as u32));
    bytes.extend_from_slice(&body);
    bytes.extend_from_slice(&mpeg_audio_frames(2));
    bytes
}

/// Builds a minimal but lofty-readable MP3: an ID3v2.3 tag carrying a single
/// `COMM` frame with the given 3-byte `language` and `text`, followed by two
/// MPEG-1 Layer III frames so lofty can read audio properties. `language` is
/// written verbatim — including malformed values like `\0\0\0` that lofty
/// accepts on read but refuses to write — which is exactly the on-disk state
/// issue #193 must heal.
fn mp3_with_comment_language(language: [u8; 3], text: &str) -> Vec<u8> {
    fn synchsafe(mut value: u32) -> [u8; 4] {
        let mut out = [0u8; 4];
        for slot in out.iter_mut().rev() {
            *slot = (value & 0x7f) as u8;
            value >>= 7;
        }
        out
    }

    // COMM content: encoding (Latin-1) + language + empty description + text.
    let mut content = vec![0x00];
    content.extend_from_slice(&language);
    content.push(0x00);
    content.extend_from_slice(text.as_bytes());

    let mut frame = Vec::new();
    frame.extend_from_slice(b"COMM");
    frame.extend_from_slice(&(content.len() as u32).to_be_bytes());
    frame.extend_from_slice(&[0x00, 0x00]); // frame flags
    frame.extend_from_slice(&content);

    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"ID3");
    bytes.extend_from_slice(&[0x03, 0x00, 0x00]); // v2.3.0, no tag flags
    bytes.extend_from_slice(&synchsafe(frame.len() as u32));
    bytes.extend_from_slice(&frame);

    // Two CBR MPEG-1 Layer III frames (128 kbps, 44.1 kHz, stereo → 417
    // bytes each). lofty only parses the frame header, so zeroed audio data
    // suffices for it to report properties and accept the file.
    for _ in 0..2 {
        let mut mpeg_frame = vec![0xFF, 0xFB, 0x90, 0x00];
        mpeg_frame.resize(417, 0x00);
        bytes.extend_from_slice(&mpeg_frame);
    }

    bytes
}

/// Performs one tag-write kind against a crafted MP3 whose only `COMM` frame
/// carries the malformed `\0\0\0` language that made every mirror attempt
/// fail (#193). Asserts the write now succeeds, the comment text is
/// preserved, and the language is healed to `XXX`. Without the repair the
/// write returns `WriteFailed` and this fails.
fn assert_write_heals_invalid_language(
    write: impl Fn(&LoftyMetadataService, &Path) -> MetadataResult<()>,
) {
    let root = unique_test_directory();
    fs::create_dir_all(&root).expect("create test directory");
    let path = root.join("malformed.mp3");
    fs::write(&path, mp3_with_comment_language([0, 0, 0], "hello")).expect("write fixture");

    write(&LoftyMetadataService, &path).expect("write heals the malformed language and succeeds");

    let back = lofty::read_from_path(&path).expect("re-read written file");
    let tag = back.primary_tag().expect("primary tag");
    assert_eq!(
        tag.comment().as_deref(),
        Some("hello"),
        "comment text preserved across the heal"
    );
    let comment = tag
        .get_items(ItemKey::Comment)
        .next()
        .expect("comment item present");
    assert_eq!(
        comment.lang(),
        b"XXX",
        "language normalized to the spec placeholder"
    );

    fs::remove_dir_all(root).expect("remove test directory");
}

#[test]
fn write_rating_heals_invalid_comment_language() {
    assert_write_heals_invalid_language(|service, path| {
        service.write_tags(
            path,
            TagWrite {
                rating: Some(Rating::new(4).expect("valid rating")),
                ..TagWrite::default()
            },
        )
    });
}

#[test]
fn write_metadata_heals_invalid_comment_language() {
    // A metadata write that does not touch the comment still carries the
    // pre-existing malformed frame through, so it must heal it too.
    assert_write_heals_invalid_language(|service, path| {
        service.write_tags(
            path,
            TagWrite {
                metadata: MetadataChange {
                    title: FieldChange::Set("Title".to_owned()),
                    ..MetadataChange::default()
                },
                ..TagWrite::default()
            },
        )
    });
}

#[test]
fn write_artwork_heals_invalid_comment_language() {
    assert_write_heals_invalid_language(|service, path| {
        service.write_tags(
            path,
            TagWrite {
                artwork: FieldChange::Set(tiny_png()),
                ..TagWrite::default()
            },
        )
    });
}

#[test]
fn write_preserves_a_valid_comment_language() {
    // The inverse guard: a file whose comment language is already valid must
    // not be rewritten to `XXX`.
    let root = unique_test_directory();
    fs::create_dir_all(&root).expect("create test directory");
    let path = root.join("valid.mp3");
    fs::write(&path, mp3_with_comment_language(*b"eng", "hello")).expect("write fixture");

    LoftyMetadataService
        .write_tags(
            &path,
            TagWrite {
                rating: Some(Rating::new(3).expect("valid rating")),
                ..TagWrite::default()
            },
        )
        .expect("write a valid-language file");

    let back = lofty::read_from_path(&path).expect("re-read written file");
    let tag = back.primary_tag().expect("primary tag");
    let comment = tag
        .get_items(ItemKey::Comment)
        .next()
        .expect("comment item present");
    assert_eq!(comment.lang(), b"eng", "a valid language is left untouched");
    assert_eq!(tag.comment().as_deref(), Some("hello"));

    fs::remove_dir_all(root).expect("remove test directory");
}

pub(crate) fn synchsafe_size(mut value: u32) -> [u8; 4] {
    let mut out = [0u8; 4];
    for slot in out.iter_mut().rev() {
        *slot = (value & 0x7f) as u8;
        value >>= 7;
    }
    out
}

/// A minimal valid ID3v2.3 tag wrapping `payload` arbitrary body bytes.
fn id3v2_3_tag(payload: &[u8]) -> Vec<u8> {
    let mut tag = b"ID3".to_vec();
    tag.extend_from_slice(&[0x03, 0x00, 0x00]);
    tag.extend_from_slice(&synchsafe_size(payload.len() as u32));
    tag.extend_from_slice(payload);
    tag
}

/// `count` MPEG-1 Layer III, 128 kbps, 44.1 kHz frames (417 bytes each).
/// Only the 4-byte header is parsed by lofty, so zeroed payload is fine.
pub(crate) fn mpeg_audio_frames(count: usize) -> Vec<u8> {
    let mut bytes = Vec::new();
    for _ in 0..count {
        let mut frame = vec![0xFF, 0xFB, 0x90, 0x00];
        frame.resize(417, 0x00);
        bytes.extend_from_slice(&frame);
    }
    bytes
}

fn mp3_with_popm(email: &str, rating: u8, play_counter: u64) -> Vec<u8> {
    let mut bytes = id3v2_3_tag(&popm_frame(email, rating, play_counter));
    bytes.extend_from_slice(&mpeg_audio_frames(4));
    bytes
}

/// An ID3v2.3 POPM frame.
fn popm_frame(email: &str, rating: u8, play_counter: u64) -> Vec<u8> {
    let mut content = email.as_bytes().to_vec();
    content.push(0);
    content.push(rating);
    content.extend_from_slice(&play_counter.to_be_bytes());
    id3v2_3_frame("POPM", &content)
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct RawPopm {
    email: String,
    rating: u8,
    play_counter: u64,
}

fn raw_popm(path: &Path) -> Option<RawPopm> {
    let bytes = fs::read(path).ok()?;
    let offset = bytes.windows(4).position(|window| window == b"POPM")?;
    let size_start = offset.checked_add(4)?;
    let content_start = offset.checked_add(10)?;
    let size = u32::from_be_bytes(bytes.get(size_start..size_start + 4)?.try_into().ok()?);
    let content_end = content_start.checked_add(size as usize)?;
    let content = bytes.get(content_start..content_end)?;
    let email_end = content.iter().position(|byte| *byte == 0)?;
    let email = String::from_utf8(content[..email_end].to_vec()).ok()?;
    let rating = *content.get(email_end + 1)?;
    let counter = content.get(email_end + 2..)?;
    let play_counter = counter
        .iter()
        .fold(0_u64, |value, byte| (value << 8) | u64::from(*byte));
    Some(RawPopm {
        email,
        rating,
        play_counter,
    })
}

/// A 1×1 PNG that passes Sustain's artwork policy.
pub(crate) fn tiny_png() -> Vec<u8> {
    vec![
        0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x04, 0x00, 0x00, 0x00, 0xb5,
        0x1c, 0x0c, 0x02, 0x00, 0x00, 0x00, 0x0b, 0x49, 0x44, 0x41, 0x54, 0x78, 0xda, 0x63, 0x64,
        0xf8, 0x0f, 0x00, 0x01, 0x05, 0x01, 0x01, 0x27, 0x18, 0xe3, 0x66, 0x00, 0x00, 0x00, 0x00,
        0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
    ]
}

/// Builds an MP3 whose audio is pushed past lofty's write-time detection
/// window by `leading`, writes to it via `write`, and asserts the write now
/// succeeds, the audio stream is preserved byte-for-byte, the file re-reads,
/// the requested edit survived (`verify_written`), and the heal is permanent.
/// Without the leading-region heal lofty returns `UnknownFormat` and the write
/// fails (#193 follow-up).
fn assert_write_heals_leading_region(
    leading: Vec<u8>,
    write: impl Fn(&LoftyMetadataService, &Path) -> MetadataResult<()>,
    verify_written: impl Fn(&Path),
) {
    let mut fixture = leading;
    fixture.extend_from_slice(&mpeg_audio_frames(6));
    // The defect must actually exceed lofty's tolerated junk window, otherwise
    // the heal would never be exercised.
    let audio_offset =
        super::mpeg_frame::first_audio_frame_offset(&fixture).expect("fixture has audio");
    assert!(audio_offset > 1024, "fixture must reproduce the defect");
    let expected_audio = fixture[audio_offset..].to_vec();

    let root = unique_test_directory();
    fs::create_dir_all(&root).expect("create test directory");
    let path = root.join("leading.mp3");
    fs::write(&path, &fixture).expect("write fixture");

    write(&LoftyMetadataService, &path).expect("write heals the leading region and succeeds");

    let healed = fs::read(&path).expect("read healed file");
    let healed_offset =
        super::mpeg_frame::first_audio_frame_offset(&healed).expect("healed file has audio");
    assert_eq!(
        &healed[healed_offset..],
        expected_audio.as_slice(),
        "audio stream preserved byte-for-byte"
    );
    assert!(
        lofty::read_from_path(&path).is_ok(),
        "healed file re-reads cleanly"
    );

    // The heal must carry the requested edit through, not merely preserve the
    // audio: a heal that silently dropped the rating or artwork would still
    // pass every check above.
    verify_written(&path);

    // The heal is permanent. lofty's own writer — the path that rejected the
    // original with `UnknownFormat` — now accepts the healed file directly, so
    // a subsequent write goes through lofty's normal path instead of compacting
    // the leading region again.
    let reopened = lofty::read_from_path(&path).expect("re-read healed file");
    let probe = root.join("probe.mp3");
    fs::copy(&path, &probe).expect("stage a copy for the lofty-native write probe");
    reopened
        .save_to_path(&probe, WriteOptions::default())
        .expect("lofty's normal write path accepts the healed file");

    fs::remove_dir_all(root).expect("remove test directory");
}

#[test]
fn write_rating_heals_an_mp3_with_stacked_id3v2_tags() {
    // Two consecutive padding-only ID3v2 tags, as some taggers leave behind.
    // An all-zero body is valid ID3v2 padding, so lofty reads the file but
    // refuses to rewrite it because the audio sits past its detection window.
    let mut leading = id3v2_3_tag(&[0x00; 40]);
    leading.extend_from_slice(&id3v2_3_tag(&[0x00; 1500]));
    assert_write_heals_leading_region(
        leading,
        |service, path| {
            service.write_tags(
                path,
                TagWrite {
                    rating: Some(Rating::new(4).expect("valid rating")),
                    ..TagWrite::default()
                },
            )
        },
        |path| {
            let tags = LoftyMetadataService
                .read_initial_tags(path)
                .expect("re-read healed tags");
            assert_eq!(
                tags.rating,
                Rating::new(4).expect("valid rating"),
                "the written rating survived the heal"
            );
        },
    );
}

#[test]
fn a_write_to_an_mp3_with_stacked_id3v2_tags_reads_back_as_written() {
    // Windows Media Player's v2.3 tag, then a ripper's v2.4 tag right
    // behind it, and an ID3v1 tag at the end (#510). lofty reads the two
    // ID3v2 tags as one, the later frames winning, and writes the first.
    let priv_frame = |owner: &str, data: &[u8]| {
        let mut content = owner.as_bytes().to_vec();
        content.push(0x00);
        content.extend_from_slice(data);
        id3v2_3_frame("PRIV", &content)
    };
    let mut fixture = id3v2_3_tag(
        &[
            priv_frame("WM/MediaClassPrimaryID", &[0xbc; 16]),
            priv_frame("WM/MediaClassSecondaryID", &[0x00; 16]),
            priv_frame("PeakValue", &[0xff, 0x7f, 0x00, 0x00]),
            priv_frame("AverageLevel", &[0x3f, 0x12, 0x00, 0x00]),
            id3v2_3_text_frame("TCON", "Other"),
        ]
        .concat(),
    );
    let second_tag = [
        id3v2_4_text_frame("TIT2", "Old Title"),
        id3v2_4_text_frame("TCON", "Funk"),
        id3v2_4_text_frame("TRCK", "6/12"),
    ]
    .concat();
    fixture.extend_from_slice(b"ID3");
    fixture.extend_from_slice(&[0x04, 0x00, 0x00]);
    fixture.extend_from_slice(&synchsafe_size(second_tag.len() as u32));
    fixture.extend_from_slice(&second_tag);
    let audio = mpeg_audio_frames(6);
    fixture.extend_from_slice(&audio);
    let mut id3v1 = b"TAG".to_vec();
    id3v1.resize(127, 0x00);
    id3v1.push(12);
    fixture.extend_from_slice(&id3v1);

    let root = unique_test_directory();
    fs::create_dir_all(&root).expect("create test directory");
    let path = root.join("stacked.mp3");
    fs::write(&path, &fixture).expect("write fixture");

    LoftyMetadataService
        .write_tags(
            &path,
            TagWrite {
                metadata: MetadataChange {
                    title: FieldChange::Set("New Title".to_owned()),
                    genre: FieldChange::Set("Soul".to_owned()),
                    ..MetadataChange::default()
                },
                ..TagWrite::default()
            },
        )
        .expect("write to stacked tags");

    let tags = LoftyMetadataService
        .read_persisted_tags(&path)
        .expect("re-read written tags");
    assert_eq!(tags.metadata.title.as_deref(), Some("New Title"));
    assert_eq!(tags.metadata.genre.as_deref(), Some("Soul"));
    assert_eq!(
        tags.metadata.track_number,
        Some(6),
        "the later tag's frames are kept"
    );
    assert_eq!(tags.metadata.track_total, Some(12));

    let written = fs::read(&path).expect("read written file");
    let audio_start =
        super::mpeg_frame::first_audio_frame_offset(&written).expect("written file has audio");
    assert_eq!(
        written[..audio_start]
            .windows(3)
            .filter(|window| window == b"ID3")
            .count(),
        1,
        "one ID3v2 tag is left"
    );
    assert_eq!(
        &written[audio_start..],
        [audio, id3v1].concat().as_slice(),
        "audio and ID3v1 tag kept byte for byte"
    );

    fs::remove_dir_all(root).expect("remove test directory");
}

#[test]
fn the_first_frame_is_found_past_padding_that_follows_a_tag_over_a_mebibyte() {
    // A valid tag carrying large artwork, then junk before the audio.
    let mut fixture = id3v2_3_tag(&vec![0x00; 2 * 1024 * 1024]);
    let tag_end = fixture.len();
    fixture.extend_from_slice(&[0x00; 4096]);
    fixture.extend_from_slice(&mpeg_audio_frames(6));

    assert_eq!(
        super::mpeg_frame::first_audio_frame_offset(&fixture),
        Some(tag_end + 4096)
    );
}

#[test]
fn write_refuses_to_heal_a_leading_region_that_holds_an_ape_tag() {
    // A leading APE tag large enough to push the audio past lofty's write
    // window. Compacting the region would delete the APE tag, which Sustain
    // does not rewrite, so the write fails and the file stays as it was.
    let mut fixture = id3v2_3_tag(&[0x00; 40]);
    fixture.extend_from_slice(&ape_tag_with_comment(&"a".repeat(2048)));
    fixture.extend_from_slice(&mpeg_audio_frames(6));
    let audio_offset =
        super::mpeg_frame::first_audio_frame_offset(&fixture).expect("fixture has audio");
    assert!(audio_offset > 1024, "fixture must reproduce the defect");

    let root = unique_test_directory();
    fs::create_dir_all(&root).expect("create test directory");
    let path = root.join("leading-ape.mp3");
    fs::write(&path, &fixture).expect("write fixture");
    assert!(
        lofty::read_from_path(&path)
            .expect("lofty reads the fixture")
            .tag(TagType::Ape)
            .is_some(),
        "lofty sees the leading APE tag"
    );

    assert_eq!(
        LoftyMetadataService.write_tags(
            &path,
            TagWrite {
                rating: Some(Rating::new(4).expect("valid rating")),
                ..TagWrite::default()
            }
        ),
        Err(MetadataError::WriteFailed)
    );
    assert_eq!(
        fs::read(&path).expect("read file"),
        fixture,
        "file untouched"
    );

    fs::remove_dir_all(root).expect("remove test directory");
}

/// An APEv2 tag, header and footer included, holding one `Comment` item.
fn ape_tag_with_comment(comment: &str) -> Vec<u8> {
    let mut item = (comment.len() as u32).to_le_bytes().to_vec();
    item.extend_from_slice(&0_u32.to_le_bytes()); // UTF-8 text item
    item.extend_from_slice(b"Comment\0");
    item.extend_from_slice(comment.as_bytes());
    let preamble = |flags: u32| {
        let mut bytes = b"APETAGEX".to_vec();
        bytes.extend_from_slice(&2000_u32.to_le_bytes());
        bytes.extend_from_slice(&(item.len() as u32 + 32).to_le_bytes());
        bytes.extend_from_slice(&1_u32.to_le_bytes()); // item count
        bytes.extend_from_slice(&flags.to_le_bytes());
        bytes.extend_from_slice(&[0; 8]);
        bytes
    };
    const HAS_HEADER: u32 = 1 << 31;
    const IS_HEADER: u32 = 1 << 29;
    let mut tag = preamble(HAS_HEADER | IS_HEADER);
    tag.extend_from_slice(&item);
    tag.extend_from_slice(&preamble(HAS_HEADER));
    tag
}

#[test]
fn write_artwork_heals_an_mp3_with_oversized_padding() {
    let mut leading = id3v2_3_tag(&[0x00; 64]);
    leading.extend_from_slice(&vec![0x00; 3000]);
    assert_write_heals_leading_region(
        leading,
        |service, path| {
            service.write_tags(
                path,
                TagWrite {
                    artwork: FieldChange::Set(tiny_png()),
                    ..TagWrite::default()
                },
            )
        },
        |path| {
            let artwork = LoftyMetadataService
                .read_artwork(path)
                .expect("re-read healed artwork");
            assert_eq!(
                artwork.as_deref(),
                Some(tiny_png().as_slice()),
                "the written artwork survived the heal"
            );
        },
    );
}

#[test]
fn scanner_recurses_and_ignores_unsupported_files() {
    let root = unique_test_directory();
    let nested = root.join("nested");
    fs::create_dir_all(&nested).expect("create nested test directory");
    fs::write(root.join("one.mp3"), b"not real audio").expect("write test file");
    fs::write(nested.join("two.flac"), b"not real audio").expect("write test file");
    fs::write(root.join("notes.txt"), b"ignore").expect("write test file");

    let metadata_service =
        FakeMetadataService::for_paths([root.join("one.mp3"), nested.join("two.flac")]);
    let scan = LibraryScanner::new(&metadata_service)
        .scan(
            &root,
            &std::sync::atomic::AtomicBool::new(false),
            &BTreeMap::new(),
        )
        .expect("scan test directory");

    let scanned_paths = scan
        .tracks
        .iter()
        .map(|track| track.relative_path.as_path().to_path_buf())
        .collect::<Vec<_>>();
    assert_eq!(
        scanned_paths,
        vec![PathBuf::from("nested/two.flac"), PathBuf::from("one.mp3")]
    );
    assert_eq!(scan.skipped_unsupported_files, 1);
    assert_eq!(scan.failures, Vec::new());
    assert!(!scan.cancelled);

    fs::remove_dir_all(root).expect("remove test directory");
}

/// A staged rip keeps its audio extension, so only its name marks it as
/// Sustain's in-flight state; a scan running meanwhile must not adopt it,
/// nor anything inside one of Sustain's recovery folders.
#[test]
fn scanner_skips_sustain_workspace_files_and_folders() {
    let root = unique_test_directory();
    let recovery = root.join(".sustain-duplicate-consolidation-1");
    fs::create_dir_all(&recovery).expect("create recovery folder");
    fs::write(root.join("song.flac"), b"not real audio").expect("write test file");
    fs::write(root.join(".sustain-cd-rip-1-0.flac"), b"not real audio").expect("write staged rip");
    fs::write(recovery.join("backup.mp3"), b"not real audio").expect("write backup");
    fs::write(root.join(".hidden.mp3"), b"not real audio").expect("write hidden file");

    let metadata_service = FakeMetadataService::for_paths([
        root.join("song.flac"),
        root.join(".sustain-cd-rip-1-0.flac"),
        recovery.join("backup.mp3"),
        root.join(".hidden.mp3"),
    ]);
    let scan = LibraryScanner::new(&metadata_service)
        .scan(
            &root,
            &std::sync::atomic::AtomicBool::new(false),
            &BTreeMap::new(),
        )
        .expect("scan test directory");

    let mut scanned_paths = scan
        .tracks
        .iter()
        .map(|track| track.relative_path.as_path().to_path_buf())
        .collect::<Vec<_>>();
    scanned_paths.sort();
    assert_eq!(
        scanned_paths,
        vec![PathBuf::from(".hidden.mp3"), PathBuf::from("song.flac")]
    );
    assert_eq!(scan.failures, Vec::new());

    fs::remove_dir_all(root).expect("remove test directory");
}

#[test]
fn scanner_repairs_malformed_tags_only_when_repair_is_enabled() {
    let root = unique_test_directory();
    fs::create_dir_all(&root).expect("create test directory");
    let path = root.join("song.mp3");
    fs::write(
        &path,
        mp3_with_id3v2_4_frames(&[
            id3v2_4_text_frame("TIT2", "Good Title"),
            id3v2_4_text_frame("TDRC", "20XX"),
        ]),
    )
    .expect("write fixture");

    let observational_scan = LibraryScanner::new(&LoftyMetadataService)
        .scan(
            &root,
            &std::sync::atomic::AtomicBool::new(false),
            &BTreeMap::new(),
        )
        .expect("scan without repair");
    assert_eq!(observational_scan.tracks.len(), 1);
    assert!(observational_scan.failures.is_empty());
    assert_eq!(
        observational_scan.tracks[0].metadata.title.as_deref(),
        Some("song")
    );
    assert!(observational_scan.tracks[0].file_modified_at.is_some());
    assert!(
        LoftyMetadataService
            .read_initial_tags_with_diagnostics(&path)
            .expect("read still-malformed file")
            .repair
            .is_some()
    );

    let managed_scan = LibraryScanner::new(&LoftyMetadataService)
        .with_malformed_tag_repair(true)
        .scan(
            &root,
            &std::sync::atomic::AtomicBool::new(false),
            &BTreeMap::new(),
        )
        .expect("scan with repair");
    assert_eq!(managed_scan.tracks.len(), 1);
    assert!(managed_scan.failures.is_empty());
    assert_eq!(
        managed_scan.tracks[0].metadata.title.as_deref(),
        Some("Good Title")
    );
    assert!(managed_scan.tracks[0].file_modified_at.is_some());

    let repaired = LoftyMetadataService
        .read_initial_tags_with_diagnostics(&path)
        .expect("read repaired file");
    assert_eq!(repaired.repair, None);
    assert_eq!(repaired.tags.metadata.title.as_deref(), Some("Good Title"));

    fs::remove_dir_all(root).expect("remove test directory");
}

#[test]
fn scanner_follows_symlinked_tracks_and_folders() {
    let root = unique_test_directory();
    let targets = unique_test_directory();
    fs::create_dir_all(&root).expect("create library directory");
    fs::create_dir_all(targets.join("album")).expect("create target album");
    fs::write(targets.join("linked.mp3"), b"audio").expect("write target track");
    fs::write(targets.join("album/song.flac"), b"audio").expect("write target album track");
    std::os::unix::fs::symlink(targets.join("linked.mp3"), root.join("linked.mp3"))
        .expect("symlink track");
    std::os::unix::fs::symlink(targets.join("album"), root.join("album")).expect("symlink album");

    let metadata_service =
        FakeMetadataService::for_paths([root.join("linked.mp3"), root.join("album/song.flac")]);
    let scan = LibraryScanner::new(&metadata_service)
        .scan(
            &root,
            &std::sync::atomic::AtomicBool::new(false),
            &BTreeMap::new(),
        )
        .expect("scan symlinked library");

    let scanned_paths = scan
        .tracks
        .iter()
        .map(|track| track.relative_path.as_path().to_path_buf())
        .collect::<Vec<_>>();
    assert_eq!(
        scanned_paths,
        vec![
            PathBuf::from("album/song.flac"),
            PathBuf::from("linked.mp3")
        ]
    );
    assert!(scan.failures.is_empty());

    fs::remove_dir_all(root).expect("remove test library");
    fs::remove_dir_all(targets).expect("remove test targets");
}

/// The paths a scan of `root` indexes, given the tracks the library holds,
/// once it is checked to have failed nowhere.
fn scanned_paths_of(root: &Path, known: &[&str]) -> Vec<String> {
    let known: super::KnownTracks = known
        .iter()
        .map(|path| (TrackRelativePath::new(*path).expect("relative"), None))
        .collect();
    let scan = LibraryScanner::new(&RecordingMetadataService::default())
        .scan(root, &std::sync::atomic::AtomicBool::new(false), &known)
        .expect("scan library");
    assert!(scan.failures.is_empty(), "{:?}", scan.failures);
    assert!(scan.complete_for_missing_reconciliation);
    scan.tracks
        .iter()
        .map(|track| track.relative_path.as_path().display().to_string())
        .collect()
}

#[test]
fn another_link_to_a_walked_folder_is_neither_a_failure_nor_a_twin() {
    let root = unique_test_directory();
    let targets = unique_test_directory();
    fs::create_dir_all(root.join("real")).expect("create library folder");
    fs::create_dir_all(targets.join("album")).expect("create target album");
    fs::write(root.join("real/x.mp3"), b"audio").expect("write track");
    fs::write(targets.join("album/song.flac"), b"audio").expect("write target track");
    std::os::unix::fs::symlink(root.join("real"), root.join("again")).expect("alias folder");
    std::os::unix::fs::symlink(targets.join("album"), root.join("y")).expect("link album");
    std::os::unix::fs::symlink(targets.join("album"), root.join("z")).expect("alias album");

    assert_eq!(
        scanned_paths_of(&root, &[]),
        vec!["real/x.mp3", "y/song.flac"]
    );

    fs::remove_dir_all(root).expect("remove test library");
    fs::remove_dir_all(targets).expect("remove test targets");
}

#[test]
fn a_link_back_to_an_ancestor_is_not_a_failure() {
    let root = unique_test_directory();
    fs::create_dir_all(root.join("a")).expect("create library folder");
    fs::write(root.join("a/x.mp3"), b"audio").expect("write track");
    std::os::unix::fs::symlink(&root, root.join("a/up")).expect("link to the root");

    assert_eq!(scanned_paths_of(&root, &[]), vec!["a/x.mp3"]);

    fs::remove_dir_all(root).expect("remove test library");
}

#[test]
fn a_file_is_indexed_where_it_is_rather_than_where_a_link_names_it() {
    let root = unique_test_directory();
    fs::create_dir_all(root.join("z-real")).expect("create library folder");
    fs::write(root.join("z-real/x.mp3"), b"audio").expect("write track");
    // Both links sort before the file's own name.
    std::os::unix::fs::symlink(root.join("z-real"), root.join("a-link")).expect("link folder");
    std::os::unix::fs::symlink(root.join("z-real/x.mp3"), root.join("b.mp3")).expect("link file");

    assert_eq!(scanned_paths_of(&root, &[]), vec!["z-real/x.mp3"]);

    fs::remove_dir_all(root).expect("remove test library");
}

#[test]
fn a_file_keeps_the_names_the_library_holds_it_under() {
    let root = unique_test_directory();
    fs::create_dir_all(root.join("z-real")).expect("create library folder");
    fs::write(root.join("z-real/x.mp3"), b"audio").expect("write track");
    std::os::unix::fs::symlink(root.join("z-real"), root.join("a-link")).expect("link folder");
    std::os::unix::fs::symlink(root.join("z-real/x.mp3"), root.join("b.mp3")).expect("link file");

    assert_eq!(
        scanned_paths_of(&root, &["a-link/x.mp3"]),
        vec!["a-link/x.mp3"]
    );
    assert_eq!(
        scanned_paths_of(&root, &["a-link/x.mp3", "b.mp3"]),
        vec!["a-link/x.mp3", "b.mp3"]
    );

    fs::remove_dir_all(root).expect("remove test library");
}

#[test]
fn a_known_track_in_a_folder_that_cannot_be_listed_gains_no_twin() {
    let root = unique_test_directory();
    fs::create_dir_all(root.join("real")).expect("create library folder");
    fs::write(root.join("real/x.mp3"), b"audio").expect("write track");
    std::os::unix::fs::symlink(root.join("real/x.mp3"), root.join("b.mp3")).expect("link file");
    // The folder can be passed through, not listed.
    let filesystem = FaultInjectingScanFilesystem {
        unreadable_directory: Some(root.join("real")),
        ..FaultInjectingScanFilesystem::default()
    };

    let known: super::KnownTracks = BTreeMap::from([(
        TrackRelativePath::new("real/x.mp3").expect("relative"),
        None,
    )]);
    let scan = LibraryScanner::new(&RecordingMetadataService::default())
        .scan_with_filesystem(
            &root,
            &std::sync::atomic::AtomicBool::new(false),
            &known,
            &filesystem,
        )
        .expect("scan library");

    let paths: Vec<_> = scan
        .tracks
        .iter()
        .map(|track| track.relative_path.as_path().to_path_buf())
        .collect();
    assert_eq!(paths, vec![PathBuf::from("real/x.mp3")]);
    assert!(!scan.complete_for_missing_reconciliation);

    fs::remove_dir_all(root).expect("remove test library");
}

#[test]
fn a_file_is_kept_under_a_name_the_scan_accepts() {
    let root = unique_test_directory();
    let elsewhere = unique_test_directory();
    fs::create_dir_all(&root).expect("create library folder");
    fs::create_dir_all(&elsewhere).expect("create linked folder");
    fs::write(elsewhere.join("song.flac"), b"audio").expect("write track");
    std::os::unix::fs::symlink(elsewhere.join("song.flac"), root.join("a.txt"))
        .expect("link under a name that is not audio");
    std::os::unix::fs::symlink(elsewhere.join("song.flac"), root.join("b.flac"))
        .expect("link under an audio name");

    assert_eq!(scanned_paths_of(&root, &[]), vec!["b.flac"]);

    fs::remove_dir_all(root).expect("remove test library");
    fs::remove_dir_all(elsewhere).expect("remove linked folder");
}

#[test]
fn a_link_named_unlike_what_it_links_to_is_no_name_for_it() {
    let root = unique_test_directory();
    let elsewhere = unique_test_directory();
    fs::create_dir_all(&root).expect("create library folder");
    fs::create_dir_all(&elsewhere).expect("create linked folder");
    fs::write(elsewhere.join("song.mp3"), b"audio").expect("write track");
    fs::write(elsewhere.join("audio"), b"audio").expect("write unnamed track");
    fs::write(elsewhere.join("take.opus"), b"audio").expect("write Opus track");
    for (name, target) in [
        ("a.flac", "song.mp3"),
        ("b.mp3", "song.mp3"),
        ("c.mp3", "audio"),
        // The same format, but another extension a reader is chosen by.
        ("d.ogg", "take.opus"),
    ] {
        std::os::unix::fs::symlink(elsewhere.join(target), root.join(name)).expect("link");
    }

    assert_eq!(scanned_paths_of(&root, &[]), vec!["b.mp3"]);
    assert_eq!(
        scanned_paths_of(&root, &["a.flac", "c.mp3", "d.ogg"]),
        vec!["b.mp3"],
        "a track the library holds under such a name is not kept by it"
    );

    fs::remove_dir_all(root).expect("remove test library");
    fs::remove_dir_all(elsewhere).expect("remove linked folder");
}

#[test]
fn a_file_links_alone_reach_waits_while_a_known_name_cannot_be_looked_up() {
    let root = unique_test_directory();
    let elsewhere = unique_test_directory();
    fs::create_dir_all(root.join("closed")).expect("create closed folder");
    fs::create_dir_all(&elsewhere).expect("create linked folder");
    fs::write(elsewhere.join("song.mp3"), b"audio").expect("write track");
    std::os::unix::fs::symlink(elsewhere.join("song.mp3"), root.join("closed/song.mp3"))
        .expect("the name the library holds");
    std::os::unix::fs::symlink(elsewhere.join("song.mp3"), root.join("open.mp3"))
        .expect("another link");
    let known: super::KnownTracks = [(
        TrackRelativePath::new("closed/song.mp3").expect("relative"),
        None,
    )]
    .into_iter()
    .collect();
    let filesystem = FaultInjectingScanFilesystem {
        unreadable_directory: Some(root.join("closed")),
        unreadable_path: Some(root.join("closed/song.mp3")),
        ..FaultInjectingScanFilesystem::default()
    };

    let scan = LibraryScanner::new(&RecordingMetadataService::default())
        .scan_with_filesystem(
            &root,
            &std::sync::atomic::AtomicBool::new(false),
            &known,
            &filesystem,
        )
        .expect("scan library");

    assert_eq!(scan.tracks, Vec::new());
    assert!(!scan.failures.is_empty());

    fs::remove_dir_all(root).expect("remove test library");
    fs::remove_dir_all(elsewhere).expect("remove linked folder");
}

#[test]
fn a_known_name_under_what_is_now_a_file_names_nothing() {
    let root = unique_test_directory();
    let elsewhere = unique_test_directory();
    fs::create_dir_all(&root).expect("create library folder");
    fs::create_dir_all(&elsewhere).expect("create linked folder");
    fs::write(root.join("album"), b"a file where a folder was").expect("replace the folder");
    fs::write(elsewhere.join("song.mp3"), b"audio").expect("write track");
    std::os::unix::fs::symlink(elsewhere.join("song.mp3"), root.join("new.mp3"))
        .expect("link a new track");

    assert_eq!(
        scanned_paths_of(&root, &["album/song.mp3"]),
        vec!["new.mp3"]
    );

    fs::remove_dir_all(root).expect("remove test library");
    fs::remove_dir_all(elsewhere).expect("remove linked folder");
}

#[test]
fn a_known_name_the_walk_failed_on_keeps_links_alone_from_naming_its_file() {
    let root = unique_test_directory();
    let elsewhere = unique_test_directory();
    fs::create_dir_all(&root).expect("create library folder");
    fs::create_dir_all(&elsewhere).expect("create linked folder");
    fs::write(elsewhere.join("song.mp3"), b"audio").expect("write track");
    for name in ["closed.mp3", "open.mp3"] {
        std::os::unix::fs::symlink(elsewhere.join("song.mp3"), root.join(name)).expect("link");
    }
    let known: super::KnownTracks = [(
        TrackRelativePath::new("closed.mp3").expect("relative"),
        None,
    )]
    .into_iter()
    .collect();
    let filesystem = FaultInjectingScanFilesystem {
        unreadable_path: Some(root.join("closed.mp3")),
        ..FaultInjectingScanFilesystem::default()
    };

    let scan = LibraryScanner::new(&RecordingMetadataService::default())
        .scan_with_filesystem(
            &root,
            &std::sync::atomic::AtomicBool::new(false),
            &known,
            &filesystem,
        )
        .expect("scan library");

    assert_eq!(scan.tracks, Vec::new());
    assert_eq!(
        scan.failures
            .iter()
            .map(|failure| failure.path.clone())
            .collect::<Vec<_>>(),
        vec![root.join("closed.mp3")]
    );

    fs::remove_dir_all(root).expect("remove test library");
    fs::remove_dir_all(elsewhere).expect("remove linked folder");
}

#[test]
fn a_library_folder_given_by_a_link_is_walked_as_where_it_is() {
    let base = unique_test_directory();
    fs::create_dir_all(base.join("disk")).expect("create library folder");
    fs::write(base.join("disk/new.mp3"), b"audio").expect("write a new track");
    std::os::unix::fs::symlink(base.join("disk"), base.join("Music")).expect("link the library");
    let known: super::KnownTracks = [(
        TrackRelativePath::new("closed.mp3").expect("relative"),
        None,
    )]
    .into_iter()
    .collect();
    let filesystem = FaultInjectingScanFilesystem {
        unreadable_path: Some(base.join("Music/closed.mp3")),
        ..FaultInjectingScanFilesystem::default()
    };

    let scan = LibraryScanner::new(&RecordingMetadataService::default())
        .scan_with_filesystem(
            &base.join("Music"),
            &std::sync::atomic::AtomicBool::new(false),
            &known,
            &filesystem,
        )
        .expect("scan library");

    assert_eq!(
        scan.tracks
            .iter()
            .map(|track| track.relative_path.as_path().display().to_string())
            .collect::<Vec<_>>(),
        vec!["new.mp3"],
        "a known name that cannot be looked up holds back no file found where it is"
    );

    fs::remove_dir_all(base).expect("remove test folders");
}

#[test]
fn a_known_track_link_that_leads_to_itself_holds_back_no_new_link() {
    let root = unique_test_directory();
    let elsewhere = unique_test_directory();
    fs::create_dir_all(&root).expect("create library folder");
    fs::create_dir_all(&elsewhere).expect("create linked folder");
    std::os::unix::fs::symlink(root.join("old.mp3"), root.join("old.mp3")).expect("loop");
    fs::write(elsewhere.join("song.mp3"), b"audio").expect("write track");
    std::os::unix::fs::symlink(elsewhere.join("song.mp3"), root.join("new.mp3")).expect("link");
    let known: super::KnownTracks = [(TrackRelativePath::new("old.mp3").expect("relative"), None)]
        .into_iter()
        .collect();

    let scan = LibraryScanner::new(&RecordingMetadataService::default())
        .scan(&root, &std::sync::atomic::AtomicBool::new(false), &known)
        .expect("scan library");

    assert_eq!(
        scan.tracks
            .iter()
            .map(|track| track.relative_path.as_path().display().to_string())
            .collect::<Vec<_>>(),
        vec!["new.mp3"]
    );

    fs::remove_dir_all(root).expect("remove test library");
    fs::remove_dir_all(elsewhere).expect("remove linked folder");
}

#[test]
fn a_track_link_that_leads_to_itself_is_one_failure() {
    let root = unique_test_directory();
    fs::create_dir_all(&root).expect("create library folder");
    std::os::unix::fs::symlink(root.join("loop.mp3"), root.join("loop.mp3")).expect("link");
    let known: super::KnownTracks = [(TrackRelativePath::new("loop.mp3").expect("relative"), None)]
        .into_iter()
        .collect();

    let scan = LibraryScanner::new(&RecordingMetadataService::default())
        .scan(&root, &std::sync::atomic::AtomicBool::new(false), &known)
        .expect("scan library");

    assert_eq!(
        scan.failures
            .iter()
            .map(|failure| failure.path.clone())
            .collect::<Vec<_>>(),
        vec![root.join("loop.mp3")]
    );

    fs::remove_dir_all(root).expect("remove test library");
}

#[test]
fn a_repair_through_a_link_leaves_the_link_a_link() {
    let root = unique_test_directory();
    let elsewhere = unique_test_directory();
    fs::create_dir_all(&root).expect("create library folder");
    fs::create_dir_all(&elsewhere).expect("create linked folder");
    fs::write(
        elsewhere.join("song.mp3"),
        mp3_with_id3v2_4_frames(&[
            id3v2_4_text_frame("TIT2", "Good Title"),
            id3v2_4_text_frame("TDRC", "20XX"),
        ]),
    )
    .expect("write fixture");
    std::os::unix::fs::symlink(elsewhere.join("song.mp3"), root.join("song.mp3")).expect("link");

    let scan = LibraryScanner::new(&LoftyMetadataService)
        .with_malformed_tag_repair(true)
        .scan(
            &root,
            &std::sync::atomic::AtomicBool::new(false),
            &super::KnownTracks::new(),
        )
        .expect("scan library");

    assert!(scan.failures.is_empty(), "{:?}", scan.failures);
    assert!(
        fs::symlink_metadata(root.join("song.mp3"))
            .expect("the link is there")
            .file_type()
            .is_symlink()
    );
    let repaired = LoftyMetadataService
        .read_initial_tags_with_diagnostics(&elsewhere.join("song.mp3"))
        .expect("read repaired file");
    assert_eq!(repaired.repair, None);

    fs::remove_dir_all(root).expect("remove test library");
    fs::remove_dir_all(elsewhere).expect("remove linked folder");
}

/// Lists one folder of many entries, asking the walk to stop on the first
/// one listed, and counts the entries listed.
struct CancellingListing {
    cancellation: &'static std::sync::atomic::AtomicBool,
    listed: std::rc::Rc<std::cell::Cell<usize>>,
}

impl WalkFilesystem for CancellingListing {
    fn read_directory(
        &self,
        path: &Path,
    ) -> io::Result<Box<dyn Iterator<Item = io::Result<PathBuf>>>> {
        let cancellation = self.cancellation;
        let listed = std::rc::Rc::clone(&self.listed);
        let path = path.to_path_buf();
        Ok(Box::new((0..1000).map(move |index| {
            cancellation.store(true, std::sync::atomic::Ordering::SeqCst);
            listed.set(listed.get() + 1);
            Ok(path.join(format!("{index}.mp3")))
        })))
    }

    fn symlink_metadata(&self, path: &Path) -> io::Result<fs::Metadata> {
        fs::symlink_metadata(path)
    }

    fn metadata(&self, path: &Path) -> io::Result<fs::Metadata> {
        fs::metadata(path)
    }

    fn canonicalize(&self, path: &Path) -> io::Result<PathBuf> {
        fs::canonicalize(path)
    }
}

#[test]
fn a_walk_cancelled_while_listing_a_folder_stops_listing_it() {
    static CANCELLATION: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let root = unique_test_directory();
    fs::create_dir_all(&root).expect("create library folder");
    let listed = std::rc::Rc::new(std::cell::Cell::new(0));

    let walk = crate::walk::walk_files_with(
        &crate::walk::WalkRequest {
            roots: std::slice::from_ref(&root),
            known: &std::collections::HashSet::new(),
            accept: &crate::is_audio_name_for,
            skip: &|_| false,
            cancellation: &CANCELLATION,
        },
        &CancellingListing {
            cancellation: &CANCELLATION,
            listed: std::rc::Rc::clone(&listed),
        },
    );

    assert!(walk.cancelled);
    assert_eq!(listed.get(), 1);

    fs::remove_dir_all(root).expect("remove test library");
}

#[test]
fn a_library_folder_named_like_sustain_workspace_is_scanned() {
    let root =
        unique_test_directory().join(format!("{}music", super::SUSTAIN_WORKSPACE_NAME_PREFIX));
    fs::create_dir_all(&root).expect("create library folder");
    fs::write(root.join("x.mp3"), b"audio").expect("write track");

    assert_eq!(scanned_paths_of(&root, &[]), vec!["x.mp3"]);

    fs::remove_dir_all(root.parent().expect("parent")).expect("remove test library");
}

#[test]
fn a_file_with_two_names_and_no_link_is_one_track() {
    let root = unique_test_directory();
    fs::create_dir_all(&root).expect("create library folder");
    fs::write(root.join("x.mp3"), b"audio").expect("write track");
    fs::hard_link(root.join("x.mp3"), root.join("y.mp3")).expect("hard link");

    assert_eq!(scanned_paths_of(&root, &[]), vec!["x.mp3"]);
    assert_eq!(scanned_paths_of(&root, &["y.mp3"]), vec!["y.mp3"]);
    assert_eq!(
        scanned_paths_of(&root, &["x.mp3", "y.mp3"]),
        vec!["x.mp3", "y.mp3"],
        "tracks the library holds keep their names"
    );

    fs::remove_dir_all(root).expect("remove test library");
}

#[test]
fn scanner_records_broken_symlinks_as_failures() {
    let root = unique_test_directory();
    fs::create_dir_all(&root).expect("create library directory");
    std::os::unix::fs::symlink(root.join("missing.mp3"), root.join("broken.mp3"))
        .expect("create broken symlink");

    let scan = LibraryScanner::new(&FakeMetadataService::default())
        .scan(
            &root,
            &std::sync::atomic::AtomicBool::new(false),
            &BTreeMap::new(),
        )
        .expect("scan library");

    assert!(scan.tracks.is_empty());
    assert_eq!(scan.failures.len(), 1);
    assert!(!scan.complete_for_missing_reconciliation);

    fs::remove_dir_all(root).expect("remove test library");
}

#[test]
fn scanner_returns_partial_results_when_cancellation_is_observed() {
    let root = unique_test_directory();
    fs::create_dir_all(&root).expect("create test directory");
    fs::write(root.join("a.mp3"), b"audio").expect("write a.mp3");
    fs::write(root.join("b.flac"), b"audio").expect("write b.flac");

    let metadata_service =
        FakeMetadataService::for_paths([root.join("a.mp3"), root.join("b.flac")]);
    // Pre-set the cancellation flag so the very first per-entry
    // check inside the scanner trips. The walk must abort before
    // visiting any audio file and the result must report
    // `cancelled = true` so callers know not to treat unwalked
    // tracks as missing.
    let cancellation = std::sync::atomic::AtomicBool::new(true);
    let scan = LibraryScanner::new(&metadata_service)
        .scan(&root, &cancellation, &BTreeMap::new())
        .expect("scan test directory");

    assert!(scan.cancelled);
    assert!(!scan.complete_for_missing_reconciliation);
    assert!(scan.tracks.is_empty());

    fs::remove_dir_all(root).expect("remove test directory");
}

#[test]
fn scanner_marks_nested_directory_read_failure_incomplete() {
    let root = unique_test_directory();
    let nested = root.join("nested");
    fs::create_dir_all(&nested).expect("create nested test directory");
    let filesystem = FaultInjectingScanFilesystem {
        unreadable_directory: Some(nested),
        ..FaultInjectingScanFilesystem::default()
    };

    let scan = LibraryScanner::new(&FakeMetadataService::default())
        .scan_with_filesystem(
            &root,
            &std::sync::atomic::AtomicBool::new(false),
            &BTreeMap::new(),
            &filesystem,
        )
        .expect("scan test directory");

    assert!(!scan.complete_for_missing_reconciliation);
    assert_eq!(scan.failures.len(), 1);

    fs::remove_dir_all(root).expect("remove test directory");
}

#[test]
fn scanner_records_directory_iterator_errors_instead_of_flattening_them() {
    let root = unique_test_directory();
    fs::create_dir_all(&root).expect("create test directory");
    let track_path = root.join("one.mp3");
    fs::write(&track_path, b"audio").expect("write test file");
    let filesystem = FaultInjectingScanFilesystem {
        entry_error_directory: Some(root.clone()),
        ..FaultInjectingScanFilesystem::default()
    };

    let scan = LibraryScanner::new(&FakeMetadataService::for_paths([track_path]))
        .scan_with_filesystem(
            &root,
            &std::sync::atomic::AtomicBool::new(false),
            &BTreeMap::new(),
            &filesystem,
        )
        .expect("scan test directory");

    assert_eq!(scan.tracks.len(), 1, "safe rows remain usable");
    assert!(!scan.complete_for_missing_reconciliation);
    assert_eq!(scan.failures.len(), 1);

    fs::remove_dir_all(root).expect("remove test directory");
}

#[test]
fn scanner_marks_stat_failures_incomplete() {
    let root = unique_test_directory();
    fs::create_dir_all(&root).expect("create test directory");
    let track_path = root.join("one.mp3");
    fs::write(&track_path, b"audio").expect("write test file");
    let filesystem = FaultInjectingScanFilesystem {
        unreadable_path: Some(track_path),
        ..FaultInjectingScanFilesystem::default()
    };

    let scan = LibraryScanner::new(&FakeMetadataService::default())
        .scan_with_filesystem(
            &root,
            &std::sync::atomic::AtomicBool::new(false),
            &BTreeMap::new(),
            &filesystem,
        )
        .expect("scan test directory");

    assert!(scan.tracks.is_empty());
    assert!(!scan.complete_for_missing_reconciliation);
    assert_eq!(scan.failures.len(), 1);

    fs::remove_dir_all(root).expect("remove test directory");
}

#[test]
fn atomic_write_keeps_open_readers_on_the_original_inode() {
    use std::io::Read;

    let root = unique_test_directory();
    fs::create_dir_all(&root).expect("create test directory");
    let path = root.join("audio.bin");
    fs::write(&path, b"original-payload-bytes").expect("seed original file");

    // Open the file before the atomic write — this is the moment
    // that stands in for GStreamer holding an open fd on the
    // currently playing track.
    let mut pre_existing_reader = fs::File::open(&path).expect("open before replace");

    atomic_write_via_rename(&path, read_now(&path), |temp_path| {
        fs::write(temp_path, b"replacement-payload").map_err(|_| MetadataError::WriteFailed)
    })
    .expect("atomic write succeeds");

    // The pre-existing reader must still see the original bytes.
    // If rename(2) were not preserving the prior inode for open
    // file descriptors, this would read either the new bytes or a
    // torn mixture — both would manifest as audio glitches in
    // GStreamer.
    let mut observed = Vec::new();
    pre_existing_reader
        .read_to_end(&mut observed)
        .expect("read pre-existing handle");
    assert_eq!(observed.as_slice(), b"original-payload-bytes");

    // A fresh open after the rename sees the replacement bytes.
    let post_swap = fs::read(&path).expect("read after replace");
    assert_eq!(post_swap.as_slice(), b"replacement-payload");

    fs::remove_dir_all(root).expect("remove test directory");
}

/// The version of the file at `path` as a caller reading it now sees.
fn read_now(path: &Path) -> SourceVersion {
    SourceVersion::of(&fs::File::open(path).expect("open the file")).expect("stat it")
}

#[test]
fn atomic_write_leaves_no_temp_file_when_modify_step_fails() {
    let root = unique_test_directory();
    fs::create_dir_all(&root).expect("create test directory");
    let path = root.join("audio.bin");
    fs::write(&path, b"original").expect("seed original file");

    let result = atomic_write_via_rename(&path, read_now(&path), |_temp_path| {
        Err::<(), _>(MetadataError::WriteFailed)
    });
    assert_eq!(result, Err(MetadataError::WriteFailed));

    // The destination still holds the original content — failure
    // never replaces the user's file with partial bytes.
    let on_disk = fs::read(&path).expect("read after failure");
    assert_eq!(on_disk.as_slice(), b"original");

    // No `.sustain-*.tmp` debris lingers next to the audio file.
    #[allow(
        clippy::case_sensitive_file_extension_comparisons,
        reason = "Sustain's temporary-file suffix is the exact lowercase ASCII literal .tmp"
    )]
    let leftovers: Vec<_> = fs::read_dir(&root)
        .expect("list test directory")
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.contains("sustain-") && name.ends_with(".tmp"))
        .collect();
    assert!(
        leftovers.is_empty(),
        "expected no temp files, found: {leftovers:?}"
    );

    fs::remove_dir_all(root).expect("remove test directory");
}

#[test]
fn hash_file_content_returns_sha256_hex() {
    let root = unique_test_directory();
    fs::create_dir_all(&root).expect("create test directory");
    let path = root.join("track.flac");
    fs::write(&path, b"abc").expect("write file");

    let hash = hash_file_content(&path).expect("hash file");

    assert_eq!(
        hash.as_str(),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );

    fs::remove_dir_all(root).expect("remove test directory");
}

#[test]
fn scanner_skips_reparsing_unchanged_files_and_reports_them_present() {
    let root = unique_test_directory();
    fs::create_dir_all(&root).expect("create test directory");
    let unchanged = root.join("unchanged.mp3");
    let changed = root.join("changed.mp3");
    fs::write(&unchanged, b"audio").expect("write unchanged");
    fs::write(&changed, b"audio").expect("write changed");

    // Build the "already known" fingerprints from the real on-disk stat.
    // The unchanged file's fingerprint matches exactly; the changed file's
    // recorded size is stale, so its fingerprint will not match and it must
    // be re-parsed.
    let unchanged_meta = fs::symlink_metadata(&unchanged).expect("stat unchanged");
    let changed_meta = fs::symlink_metadata(&changed).expect("stat changed");
    let unchanged_relative = TrackRelativePath::new("unchanged.mp3").expect("relative");
    let changed_relative = TrackRelativePath::new("changed.mp3").expect("relative");
    let mut known = BTreeMap::new();
    known.insert(
        unchanged_relative.clone(),
        ScanFingerprint::new(
            unchanged_meta.len(),
            unchanged_meta.modified().expect("mtime"),
        ),
    );
    known.insert(
        changed_relative.clone(),
        ScanFingerprint::new(
            changed_meta.len() + 1,
            changed_meta.modified().expect("mtime"),
        ),
    );

    let metadata_service = RecordingMetadataService::default();
    let scan = LibraryScanner::new(&metadata_service)
        .scan(&root, &std::sync::atomic::AtomicBool::new(false), &known)
        .expect("scan test directory");

    // Only the changed file was opened/parsed; the unchanged one was not.
    assert_eq!(metadata_service.parsed_paths(), vec![changed.clone()]);
    // The unchanged file is reported present-but-skipped, never a parsed
    // track and never a candidate for "missing".
    assert_eq!(scan.unchanged, vec![unchanged_relative]);
    let parsed: Vec<_> = scan
        .tracks
        .iter()
        .map(|track| track.relative_path.clone())
        .collect();
    assert_eq!(parsed, vec![changed_relative]);
    // The re-parsed track records a fresh mtime so the next scan can skip it.
    assert!(scan.tracks[0].file_modified_at.is_some());

    fs::remove_dir_all(root).expect("remove test directory");
}

#[test]
fn scanner_reparses_when_only_mtime_differs() {
    let root = unique_test_directory();
    fs::create_dir_all(&root).expect("create test directory");
    let path = root.join("song.mp3");
    fs::write(&path, b"audio").expect("write file");

    // Same size, but the recorded mtime is one second older than disk:
    // the fingerprint must miss and the file must be re-parsed.
    let meta = fs::symlink_metadata(&path).expect("stat");
    let stale_mtime = meta.modified().expect("mtime") - std::time::Duration::from_secs(1);
    let relative = TrackRelativePath::new("song.mp3").expect("relative");
    let mut known = BTreeMap::new();
    known.insert(
        relative.clone(),
        ScanFingerprint::new(meta.len(), stale_mtime),
    );

    let metadata_service = RecordingMetadataService::default();
    let scan = LibraryScanner::new(&metadata_service)
        .scan(&root, &std::sync::atomic::AtomicBool::new(false), &known)
        .expect("scan test directory");

    assert_eq!(metadata_service.parsed_paths(), vec![path]);
    assert!(scan.unchanged.is_empty());
    assert_eq!(scan.tracks.len(), 1);

    fs::remove_dir_all(root).expect("remove test directory");
}

#[test]
fn scanner_retries_later_when_repair_does_not_restore_full_tag_reading() {
    let root = unique_test_directory();
    fs::create_dir_all(&root).expect("create test directory");
    let path = root.join("song.mp3");
    fs::write(&path, b"audio").expect("write file");

    let scan = LibraryScanner::new(&IncompleteRepairMetadataService)
        .with_malformed_tag_repair(true)
        .scan(
            &root,
            &std::sync::atomic::AtomicBool::new(false),
            &BTreeMap::new(),
        )
        .expect("scan test directory");

    assert_eq!(scan.tracks.len(), 1);
    assert!(scan.failures.is_empty());
    assert_eq!(scan.tracks[0].metadata.title.as_deref(), Some("Fallback"));
    assert_eq!(
        scan.tracks[0].file_modified_at, None,
        "an incomplete repair must not be fingerprinted as clean"
    );

    fs::remove_dir_all(root).expect("remove test directory");
}

#[test]
fn scanner_reads_again_a_file_another_tool_changed_before_its_repair() {
    let root = unique_test_directory();
    fs::create_dir_all(&root).expect("create test directory");
    let path = root.join("song.mp3");
    fs::write(&path, b"audio").expect("write file");

    let scan = LibraryScanner::new(&ChangedBeforeRepairMetadataService::default())
        .with_malformed_tag_repair(true)
        .scan(
            &root,
            &std::sync::atomic::AtomicBool::new(false),
            &BTreeMap::new(),
        )
        .expect("scan test directory");

    assert!(scan.failures.is_empty());
    assert_eq!(scan.tracks.len(), 1);
    assert_eq!(
        scan.tracks[0].metadata.title.as_deref(),
        Some("Fixed by another tool")
    );

    fs::remove_dir_all(root).expect("remove test directory");
}

/// A file whose tag is malformed when first read, and which another tool
/// fixes before Sustain's repair of it is saved.
#[derive(Default)]
struct ChangedBeforeRepairMetadataService {
    reads: std::sync::atomic::AtomicUsize,
}

impl MetadataService for ChangedBeforeRepairMetadataService {
    fn read_initial_tags(&self, _path: &Path) -> MetadataResult<InitialTags> {
        Err(MetadataError::ReadFailed)
    }

    fn read_initial_tags_with_diagnostics(&self, _path: &Path) -> MetadataResult<InitialTagRead> {
        let first = self
            .reads
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            == 0;
        Ok(InitialTagRead {
            tags: InitialTags {
                metadata: TrackMetadata {
                    title: Some(
                        if first {
                            "Fallback"
                        } else {
                            "Fixed by another tool"
                        }
                        .to_owned(),
                    ),
                    ..TrackMetadata::default()
                },
                rating: Rating::unrated(),
                has_embedded_artwork: false,
            },
            repair: first.then_some(MetadataRepair::MalformedTag(
                MalformedTagError::BadTimestamp,
            )),
        })
    }

    fn repair_malformed_tags(&self, _path: &Path, _repair: MetadataRepair) -> MetadataResult<bool> {
        Err(MetadataError::SourceChanged)
    }

    fn write_tags(&self, _path: &Path, _write: TagWrite) -> MetadataResult<()> {
        Ok(())
    }

    fn read_artwork(&self, _path: &Path) -> MetadataResult<Option<Vec<u8>>> {
        Ok(None)
    }
}

#[derive(Default)]
struct FakeMetadataService {
    tracks: BTreeMap<PathBuf, TrackMetadata>,
}

impl FakeMetadataService {
    fn for_paths(paths: impl IntoIterator<Item = PathBuf>) -> Self {
        Self {
            tracks: paths
                .into_iter()
                .map(|path| {
                    (
                        path,
                        TrackMetadata {
                            title: Some("Test".to_owned()),
                            ..TrackMetadata::default()
                        },
                    )
                })
                .collect(),
        }
    }
}

impl MetadataService for FakeMetadataService {
    fn read_initial_tags(&self, path: &Path) -> MetadataResult<InitialTags> {
        let metadata = self
            .tracks
            .get(path)
            .cloned()
            .ok_or(MetadataError::ReadFailed)?;
        Ok(InitialTags {
            metadata,
            rating: Rating::new(4).expect("valid test rating"),
            has_embedded_artwork: false,
        })
    }

    fn write_tags(&self, _path: &Path, _write: TagWrite) -> MetadataResult<()> {
        Ok(())
    }

    fn read_artwork(&self, _path: &Path) -> MetadataResult<Option<Vec<u8>>> {
        Ok(None)
    }
}

struct IncompleteRepairMetadataService;

impl MetadataService for IncompleteRepairMetadataService {
    fn read_initial_tags(&self, _path: &Path) -> MetadataResult<InitialTags> {
        Err(MetadataError::ReadFailed)
    }

    fn read_initial_tags_with_diagnostics(&self, _path: &Path) -> MetadataResult<InitialTagRead> {
        Ok(InitialTagRead {
            tags: InitialTags {
                metadata: TrackMetadata {
                    title: Some("Fallback".to_owned()),
                    ..TrackMetadata::default()
                },
                rating: Rating::unrated(),
                has_embedded_artwork: false,
            },
            repair: Some(MetadataRepair::MalformedTag(
                MalformedTagError::BadTimestamp,
            )),
        })
    }

    fn repair_malformed_tags(&self, _path: &Path, _repair: MetadataRepair) -> MetadataResult<bool> {
        Ok(true)
    }

    fn write_tags(&self, _path: &Path, _write: TagWrite) -> MetadataResult<()> {
        Ok(())
    }

    fn read_artwork(&self, _path: &Path) -> MetadataResult<Option<Vec<u8>>> {
        Ok(None)
    }
}

/// A metadata service that records every path it is asked to parse, so a
/// test can assert which files the scanner actually opened (and, by
/// omission, which it skipped via the size+mtime fingerprint). Accepts any
/// path and returns a fixed, valid tag set.
#[derive(Default)]
struct RecordingMetadataService {
    parsed: std::sync::Mutex<Vec<PathBuf>>,
}

impl RecordingMetadataService {
    fn parsed_paths(&self) -> Vec<PathBuf> {
        self.parsed
            .lock()
            .expect("recording lock not poisoned")
            .clone()
    }
}

impl MetadataService for RecordingMetadataService {
    #[allow(
        clippy::unwrap_in_result,
        reason = "the test double's mutex poisoning is a failed test invariant"
    )]
    fn read_initial_tags(&self, path: &Path) -> MetadataResult<InitialTags> {
        self.parsed
            .lock()
            .expect("recording lock not poisoned")
            .push(path.to_path_buf());
        Ok(InitialTags {
            metadata: TrackMetadata {
                title: Some("Test".to_owned()),
                ..TrackMetadata::default()
            },
            rating: Rating::unrated(),
            has_embedded_artwork: false,
        })
    }

    fn write_tags(&self, _path: &Path, _write: TagWrite) -> MetadataResult<()> {
        Ok(())
    }

    fn read_artwork(&self, _path: &Path) -> MetadataResult<Option<Vec<u8>>> {
        Ok(None)
    }
}

#[derive(Default)]
struct FaultInjectingScanFilesystem {
    unreadable_directory: Option<PathBuf>,
    entry_error_directory: Option<PathBuf>,
    unreadable_path: Option<PathBuf>,
}

impl WalkFilesystem for FaultInjectingScanFilesystem {
    fn read_directory(
        &self,
        path: &Path,
    ) -> io::Result<Box<dyn Iterator<Item = io::Result<PathBuf>>>> {
        if self.unreadable_directory.as_deref() == Some(path) {
            return Err(io::Error::from(io::ErrorKind::PermissionDenied));
        }
        let entries = StdWalkFilesystem.read_directory(path)?;
        if self.entry_error_directory.as_deref() == Some(path) {
            return Ok(Box::new(entries.chain(std::iter::once(Err(
                io::Error::from(io::ErrorKind::Other),
            )))));
        }
        Ok(entries)
    }

    fn symlink_metadata(&self, path: &Path) -> io::Result<fs::Metadata> {
        if self.unreadable_path.as_deref() == Some(path) {
            return Err(io::Error::from(io::ErrorKind::PermissionDenied));
        }
        StdWalkFilesystem.symlink_metadata(path)
    }

    fn metadata(&self, path: &Path) -> io::Result<fs::Metadata> {
        if self.unreadable_path.as_deref() == Some(path) {
            return Err(io::Error::from(io::ErrorKind::PermissionDenied));
        }
        StdWalkFilesystem.metadata(path)
    }

    fn canonicalize(&self, path: &Path) -> io::Result<PathBuf> {
        if self.unreadable_path.as_deref() == Some(path) {
            return Err(io::Error::from(io::ErrorKind::PermissionDenied));
        }
        StdWalkFilesystem.canonicalize(path)
    }
}

pub(crate) fn unique_test_directory() -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};

    // A wall-clock timestamp is not actually unique: two tests on
    // parallel harness threads can read the same tick (or the clock can
    // step backwards), landing in the same directory and racing each
    // other's `remove_dir_all`. Mirror the production temp-name scheme
    // (`temporary_sibling_name`) instead: a process id plus a monotonic
    // counter is collision-free within and across runs.
    static NEXT_ID: AtomicU64 = AtomicU64::new(0);
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!("sustain_metadata_test_{}_{id}", std::process::id()))
}

/// An MP3 whose ID3v2 tag of version `major` carries `extended_header`,
/// a title and a composer frame, then audio and a trailing ID3v1 tag.
/// Returns the file and where the tag ends: what follows is the payload a
/// save must keep byte for byte.
fn mp3_with_an_extended_header(
    major: u8,
    extended_header: &[u8],
    footer: bool,
) -> (Vec<u8>, usize) {
    let frames = if major == 3 {
        [
            id3v2_3_text_frame("TIT2", "Salope"),
            id3v2_3_text_frame("TCOM", "Composer"),
        ]
        .concat()
    } else {
        [
            id3v2_4_text_frame("TIT2", "Salope"),
            id3v2_4_text_frame("TCOM", "Composer"),
        ]
        .concat()
    };
    let size = synchsafe_size((extended_header.len() + frames.len() + 64) as u32);
    let flags = 0x40 | if footer { 0x10 } else { 0 };
    let mut bytes = vec![b'I', b'D', b'3', major, 0, flags];
    bytes.extend_from_slice(&size);
    bytes.extend_from_slice(extended_header);
    bytes.extend_from_slice(&frames);
    bytes.extend_from_slice(&[0; 64]);
    if footer {
        bytes.extend_from_slice(&[b'3', b'D', b'I', major, 0, flags]);
        bytes.extend_from_slice(&size);
    }
    let tag_end = bytes.len();
    bytes.extend_from_slice(&mpeg_audio_frames(4));
    let mut id3v1 = b"TAG".to_vec();
    id3v1.resize(128, b'x');
    bytes.extend_from_slice(&id3v1);
    (bytes, tag_end)
}

/// Where the ID3v2 tag opening `bytes` ends, its footer included.
fn id3v2_tag_end(bytes: &[u8]) -> usize {
    let size = bytes[6..10]
        .iter()
        .fold(0_usize, |size, byte| (size << 7) | usize::from(*byte));
    10 + size + if bytes[5] & 0x10 != 0 { 10 } else { 0 }
}

/// lofty's writer miscounts a tag with an extended header and would
/// overwrite the start of the audio (#376): the save removes a v2.4
/// extended header first, and the tag is rewritten in place of the old one
/// alone.
#[test]
fn a_tag_with_an_extended_header_is_rewritten_keeping_all_that_follows_it() {
    let root = unique_test_directory();
    fs::create_dir_all(&root).expect("create root");
    // Julien's file carries the CRC one (#376 follow-up).
    let fixtures: [(&str, &[u8], bool); 3] = [
        ("plain", &[0, 0, 0, 6, 1, 0], false),
        ("crc", &[0, 0, 0, 12, 1, 0x20, 5, 0, 0, 0, 0, 0], false),
        ("footer", &[0, 0, 0, 6, 1, 0], true),
    ];
    for (name, extended_header, footer) in fixtures {
        let path = root.join(format!("{name}.mp3"));
        let (bytes, tag_end) = mp3_with_an_extended_header(4, extended_header, footer);
        fs::write(&path, &bytes).expect("seed file");

        LoftyMetadataService
            .write_tags(
                &path,
                TagWrite {
                    metadata: MetadataChange {
                        year: FieldChange::Set(2016),
                        ..MetadataChange::default()
                    },
                    ..TagWrite::default()
                },
            )
            .map_err(|error| format!("{name}: {error:?}"))
            .expect("the year is written");

        let written = fs::read(&path).expect("read file");
        assert_eq!(written[5] & 0x40, 0, "{name}: no extended header is left");
        assert_eq!(
            &written[10..14],
            b"TIT2",
            "{name}: the frames follow the header"
        );
        assert_eq!(
            written[id3v2_tag_end(&written)..],
            bytes[tag_end..],
            "{name}: the audio and the trailing tag are kept byte for byte"
        );
        let tags = LoftyMetadataService
            .read_persisted_tags(&path)
            .expect("re-read written tags");
        assert_eq!(tags.metadata.year, Some(2016), "{name}");
        assert_eq!(tags.metadata.title.as_deref(), Some("Salope"), "{name}");
        assert_eq!(
            tags.metadata.composer.as_deref(),
            Some("Composer"),
            "{name}"
        );
    }
    fs::remove_dir_all(root).expect("remove root");
}

/// An extended header the save cannot remove — a v2.3 one, which lofty
/// reads four bytes short, finding none of the frames after it, or a size
/// the tag cannot hold — refuses the save, leaving the file as it was.
#[test]
fn a_tag_save_refuses_an_extended_header_it_cannot_remove() {
    let root = unique_test_directory();
    fs::create_dir_all(&root).expect("create root");
    let (v23, _) = mp3_with_an_extended_header(3, &[0, 0, 0, 6, 0, 0, 0, 0, 0, 0], false);
    let oversized = [b'I', b'D', b'3', 4, 0, 0x40, 0, 0, 0, 6, 0, 0, 0, 9, 1, 0];
    let fixtures: [(&str, &[u8]); 2] = [("v23", &v23), ("oversized", &oversized)];
    for (name, tag) in fixtures {
        let path = root.join(format!("{name}.mp3"));
        let mut bytes = tag.to_vec();
        if name == "oversized" {
            bytes.extend_from_slice(&mpeg_audio_frames(2));
        }
        fs::write(&path, &bytes).expect("seed file");

        let mut saved = false;
        let result = crate::tag_write::atomic_save_lofty(&path, read_now(&path), |_| {
            saved = true;
            Ok(())
        });

        assert_eq!(result, Err(MetadataError::Id3v2ExtendedHeader), "{name}");
        assert!(!saved, "{name}: lofty's writer is never run on the file");
        assert_eq!(fs::read(&path).expect("read file"), bytes, "{name}");
    }
    fs::remove_dir_all(root).expect("remove root");
}
