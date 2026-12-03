// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! The iPod layout through the engine: which iPods are refused before
//! anything is written, where the audio goes, and the catalogue a sync
//! publishes.

use super::*;
use crate::transport::{UsbDevice, VolumeFacts};

/// An iPod classic 120 GB, which needs a signed catalogue.
const CLASSIC_SYSINFO: &str = "ModelNumStr: xB562\nBuildID: 0x00000000\n";
/// A 5th-generation iPod with video, whose catalogue is unsigned.
const VIDEO_SYSINFO: &str = "ModelNumStr: xA002\n";
/// A classic's USB serial number: its FireWire GUID.
const CLASSIC_SERIAL: &str = "000A27001A2B3C4D";
/// The USB product id of every iPod classic.
const CLASSIC_USB_PRODUCT: u16 = 0x1261;
/// The USB product id of the iPod nano 5G, which Sustain does not support.
const NANO5_USB_PRODUCT: u16 = 0x1265;

/// A scratch volume posing as an iPod: `facts` stand for what the
/// filesystem would report.
struct FakeIpod {
    root: DeviceRoot,
    facts: VolumeFacts,
}

impl DeviceTransport for FakeIpod {
    fn capacity(&self) -> io::Result<DeviceCapacity> {
        self.root.capacity()
    }

    fn volume_facts(&self) -> io::Result<VolumeFacts> {
        Ok(self.facts.clone())
    }

    fn ensure_dir_all(&self, path: &DeviceRelativePath) -> io::Result<()> {
        self.root.ensure_dir_all(path)
    }

    fn is_regular_file(&self, path: &DeviceRelativePath) -> io::Result<bool> {
        self.root.is_regular_file(path)
    }

    fn regular_file_len(&self, path: &DeviceRelativePath) -> io::Result<Option<u64>> {
        self.root.regular_file_len(path)
    }

    fn read_file(&self, path: &DeviceRelativePath, limit: u64) -> io::Result<Vec<u8>> {
        self.root.read_file(path, limit)
    }

    fn write_file(&self, path: &DeviceRelativePath, bytes: &[u8]) -> io::Result<()> {
        self.root.write_file(path, bytes)
    }

    fn copy_file(
        &self,
        source_path: &Path,
        path: &DeviceRelativePath,
        expected: &SourceFileStat,
    ) -> io::Result<()> {
        self.root.copy_file(source_path, path, expected)
    }

    fn remove_file_if_exists(&self, path: &DeviceRelativePath) -> io::Result<bool> {
        self.root.remove_file_if_exists(path)
    }

    fn remove_dir_if_empty(&self, path: &DeviceRelativePath) -> io::Result<bool> {
        self.root.remove_dir_if_empty(path)
    }

    fn remove_tree_if_exists(
        &self,
        path: &DeviceRelativePath,
        cancel: &dyn Fn() -> bool,
    ) -> io::Result<bool> {
        self.root.remove_tree_if_exists(path, cancel)
    }

    fn cleanup_stale_temporary_files(
        &self,
        path: &DeviceRelativePath,
        cancel: &dyn Fn() -> bool,
    ) -> io::Result<()> {
        self.root.cleanup_stale_temporary_files(path, cancel)
    }
}

/// A FAT32 classic plugged in over USB, at `dest`, with `sysinfo`.
fn ipod(dest: &Path, sysinfo: Option<&str>) -> FakeIpod {
    if let Some(sysinfo) = sysinfo {
        let device = dest.join("iPod_Control/Device");
        std::fs::create_dir_all(&device).expect("create the Device folder");
        std::fs::write(device.join("SysInfo"), sysinfo).expect("write SysInfo");
    }
    FakeIpod {
        root: transport(dest),
        facts: VolumeFacts {
            usb_device: Some(UsbDevice {
                vendor_id: 0x05ac,
                product_id: CLASSIC_USB_PRODUCT,
                serial: Some(CLASSIC_SERIAL.to_owned()),
            }),
            ..VolumeFacts::default()
        },
    }
}

fn ipod_request(fx: &Fixture) -> SyncRequest {
    let mut req = request(fx, DeviceLayout::Ipod, Vec::new(), false);
    req.device.kind = DeviceKind::Ipod;
    req
}

fn itunesdb(dest: &Path) -> Vec<u8> {
    std::fs::read(dest.join(sustain_ipod::ITUNESDB_RELATIVE_PATH)).expect("read iTunesDB")
}

fn sync_ipod(device: &FakeIpod, req: &SyncRequest) -> Result<SyncOutcome, Box<SyncFailure>> {
    journaled_sync(device, &prepared(req), &mut |_| {}, &|| false)
}

/// What `device` says of `req` before a sync: the blocker the panel shows.
fn blocker(device: &FakeIpod, req: &SyncRequest) -> Option<SyncBlocker> {
    plan(device, req).expect("plan").blocker
}

/// Refused before the drive was changed in any way: no marker, no audio.
fn assert_untouched(dest: &Path, failure: &SyncFailure, expected: SyncBlocker) {
    assert!(
        matches!(failure.error, SyncError::Blocked(blocker) if blocker == expected),
        "refused with {expected:?}, got {}",
        failure.error
    );
    assert!(!dest.join(crate::identity::MARKER_FILE).exists());
    assert!(!dest.join("iPod_Control/Music").exists());
}

#[test]
fn a_restored_classic_gets_its_audio_and_a_signed_catalogue_of_it() {
    let fx = fixture(3);
    let device = ipod(fx.dest.path(), Some(CLASSIC_SYSINFO));
    let req = ipod_request(&fx);
    assert_eq!(blocker(&device, &req), None);

    let outcome = sync_ipod(&device, &req).expect("sync");

    assert_eq!(outcome.copied, 3);
    let mut paths: Vec<_> = outcome
        .manifest
        .iter()
        .map(|entry| entry.on_device_path.as_str().to_owned())
        .collect();
    paths.sort();
    assert_eq!(
        paths,
        [
            "iPod_Control/Music/F01/S000001.mp3",
            "iPod_Control/Music/F02/S000002.mp3",
            "iPod_Control/Music/F03/S000003.mp3",
        ]
    );
    for path in &paths {
        assert!(fx.dest.path().join(path).is_file());
    }
    let catalogue = itunesdb(fx.dest.path());
    assert_eq!(sustain_ipod::track_count(&catalogue), Some(3));
    assert_eq!(
        outcome.catalogue.databases,
        std::collections::BTreeSet::from([crate::catalogue::identity(&catalogue)]),
        "the record vouches for exactly the catalogue on the iPod"
    );
}

#[test]
fn a_track_id_names_its_file_in_base_36_across_fifty_folders() {
    let mut fx = fixture(1);
    fx.tracks[0].track_id = TrackId::new(36 * 36 + 51).expect("id");
    let device = ipod(fx.dest.path(), Some(CLASSIC_SYSINFO));
    let outcome = sync_ipod(&device, &ipod_request(&fx)).expect("sync");
    // 1347 is 50 × 26 + 47, and 1 × 36² + 1 × 36 + 15 in base 36; the name
    // is padded to six digits, so it is never one of iTunes' four letters.
    assert_eq!(
        outcome.manifest[0].on_device_path.as_str(),
        "iPod_Control/Music/F47/S00011F.mp3"
    );
}

#[test]
fn a_resync_writes_over_its_own_catalogue() {
    let fx = fixture(2);
    let device = ipod(fx.dest.path(), Some(CLASSIC_SYSINFO));
    let first = sync_ipod(&device, &ipod_request(&fx)).expect("first sync");

    let mut fewer = fx.tracks.clone();
    fewer.truncate(1);
    let req = SyncRequest {
        tracks: fewer,
        playlists: Vec::new(),
        ..resync_request(&fx, DeviceLayout::Ipod, &first, true)
    };
    let req = SyncRequest {
        device: ipod_request(&fx).device,
        ..req
    };
    assert_eq!(blocker(&device, &req), None);
    let second = sync_ipod(&device, &req).expect("second sync");

    assert_eq!((second.unchanged, second.removed), (1, 1));
    assert_eq!(
        sustain_ipod::track_count(&itunesdb(fx.dest.path())),
        Some(1)
    );
    assert!(!fx.dest.path().join("iPod_Control/Music/F02").exists());
}

#[test]
fn an_empty_catalogue_sustain_did_not_write_is_replaced() {
    let fx = fixture(1);
    let device = ipod(fx.dest.path(), Some(VIDEO_SYSINFO));
    let restored = sustain_ipod::write(
        &sustain_ipod::IpodLibrary {
            name: "iPod".into(),
            library_id: 1,
            master_playlist_id: 2,
            tracks: Vec::new(),
            playlists: Vec::new(),
        },
        sustain_ipod::Family::Video1.profile(),
        None,
    )
    .expect("write an empty catalogue");
    device
        .write_file(
            &device_path(sustain_ipod::ITUNESDB_RELATIVE_PATH),
            &restored,
        )
        .expect("write the restored catalogue");

    let req = ipod_request(&fx);
    assert_eq!(blocker(&device, &req), None);
    sync_ipod(&device, &req).expect("sync");
    assert_eq!(
        sustain_ipod::track_count(&itunesdb(fx.dest.path())),
        Some(1)
    );
}

#[test]
fn a_library_sustain_did_not_write_is_left_as_it_is() {
    let fx = fixture(2);
    let device = ipod(fx.dest.path(), Some(CLASSIC_SYSINFO));
    let first = sync_ipod(&device, &ipod_request(&fx)).expect("first sync");
    // iTunes synced the iPod since: a catalogue listing tracks that no
    // record names.
    let path = fx.dest.path().join(sustain_ipod::ITUNESDB_RELATIVE_PATH);
    let mut foreign = itunesdb(fx.dest.path());
    let last = foreign.len() - 1;
    foreign[last] ^= 0xff;
    std::fs::write(&path, &foreign).expect("write the foreign catalogue");
    std::fs::remove_file(fx.dest.path().join(crate::identity::MARKER_FILE))
        .expect("remove the marker");

    let req = SyncRequest {
        device: ipod_request(&fx).device,
        ..resync_request(&fx, DeviceLayout::Ipod, &first, true)
    };
    assert_eq!(
        blocker(&device, &req),
        Some(SyncBlocker::ForeignIpodLibrary)
    );
    let failure = sync_ipod(&device, &req).expect_err("refused");
    assert!(matches!(
        failure.error,
        SyncError::Blocked(SyncBlocker::ForeignIpodLibrary)
    ));
    assert!(!fx.dest.path().join(crate::identity::MARKER_FILE).exists());
    assert_eq!(std::fs::read(&path).expect("read"), foreign);
}

#[test]
fn a_mac_formatted_ipod_is_refused_before_anything_is_written() {
    let fx = fixture(1);
    let mut device = ipod(fx.dest.path(), Some(CLASSIC_SYSINFO));
    // Mounted read-only too, as Linux mounts a journaled HFS+ volume: the
    // format is what the user must fix.
    device.facts.hfs_plus = true;
    device.facts.read_only = true;
    let req = ipod_request(&fx);
    assert_eq!(blocker(&device, &req), Some(SyncBlocker::MacFormattedIpod));
    let failure = sync_ipod(&device, &req).expect_err("refused");
    assert_untouched(fx.dest.path(), &failure, SyncBlocker::MacFormattedIpod);
}

#[test]
fn a_read_only_ipod_is_refused_before_anything_is_written() {
    let fx = fixture(1);
    let mut device = ipod(fx.dest.path(), Some(CLASSIC_SYSINFO));
    device.facts.read_only = true;
    let failure = sync_ipod(&device, &ipod_request(&fx)).expect_err("refused");
    assert_untouched(fx.dest.path(), &failure, SyncBlocker::ReadOnlyDevice);
}

#[test]
fn an_ipod_of_unknown_model_is_refused_before_anything_is_written() {
    for sysinfo in [None, Some("ModelNumStr: xZ999\n")] {
        let fx = fixture(1);
        let mut device = ipod(fx.dest.path(), sysinfo);
        device.facts.usb_device.as_mut().expect("usb").product_id = NANO5_USB_PRODUCT;
        let req = ipod_request(&fx);
        assert_eq!(blocker(&device, &req), Some(SyncBlocker::UnsupportedIpod));
        let failure = sync_ipod(&device, &req).expect_err("refused");
        assert_untouched(fx.dest.path(), &failure, SyncBlocker::UnsupportedIpod);
    }
}

#[test]
fn a_restored_classic_with_an_empty_sysinfo_is_known_by_its_usb_product_id() {
    let fx = fixture(1);
    let device = ipod(fx.dest.path(), Some(""));
    let req = ipod_request(&fx);
    assert_eq!(blocker(&device, &req), None);
    sync_ipod(&device, &req).expect("sync");
    let guid = sustain_ipod::FirewireGuid::parse(CLASSIC_SERIAL).expect("valid GUID");
    assert_eq!(
        sustain_ipod::hash58::is_signed_by(&itunesdb(fx.dest.path()), guid),
        Some(true)
    );
}

/// Leave on `dest` the empty catalogue a restore leaves, signed for the
/// device with `serial`.
fn restored_catalogue(dest: &Path, serial: &str) {
    let library = sustain_ipod::IpodLibrary {
        name: "iPod".into(),
        library_id: 1,
        master_playlist_id: 2,
        tracks: Vec::new(),
        playlists: Vec::new(),
    };
    let guid = sustain_ipod::FirewireGuid::parse(serial).expect("valid GUID");
    let bytes = sustain_ipod::write(
        &library,
        sustain_ipod::Family::Classic.profile(),
        Some(guid),
    )
    .expect("write the catalogue");
    let path = dest.join(sustain_ipod::ITUNESDB_RELATIVE_PATH);
    std::fs::create_dir_all(path.parent().expect("parent")).expect("create the iTunes folder");
    std::fs::write(path, bytes).expect("write the catalogue");
}

#[test]
fn a_serial_that_did_not_sign_the_restored_catalogue_is_refused() {
    let fx = fixture(1);
    restored_catalogue(fx.dest.path(), "000A27001C0FFEE5");
    let device = ipod(fx.dest.path(), Some(""));
    let req = ipod_request(&fx);
    assert_eq!(
        blocker(&device, &req),
        Some(SyncBlocker::MismatchedIpodSerial)
    );
    let failure = sync_ipod(&device, &req).expect_err("refused");
    assert_untouched(fx.dest.path(), &failure, SyncBlocker::MismatchedIpodSerial);
}

#[test]
fn a_serial_that_signed_the_restored_catalogue_syncs() {
    let fx = fixture(1);
    restored_catalogue(fx.dest.path(), CLASSIC_SERIAL);
    let device = ipod(fx.dest.path(), Some(""));
    sync_ipod(&device, &ipod_request(&fx)).expect("sync");
    assert_eq!(
        sustain_ipod::track_count(&itunesdb(fx.dest.path())),
        Some(1)
    );
}

#[test]
fn a_classic_without_a_readable_serial_is_refused_and_an_unsigned_model_is_not() {
    let fx = fixture(1);
    let mut device = ipod(fx.dest.path(), Some(CLASSIC_SYSINFO));
    device.facts.usb_device = None;
    let failure = sync_ipod(&device, &ipod_request(&fx)).expect_err("refused");
    assert_untouched(fx.dest.path(), &failure, SyncBlocker::UnidentifiedIpod);

    let fx = fixture(1);
    let mut device = ipod(fx.dest.path(), Some(VIDEO_SYSINFO));
    device.facts.usb_device = None;
    sync_ipod(&device, &ipod_request(&fx)).expect("an unsigned catalogue needs no serial");
}

#[test]
fn the_serial_in_sysinfo_signs_when_the_usb_serial_is_unreadable() {
    let fx = fixture(1);
    let sysinfo = format!("{CLASSIC_SYSINFO}FirewireGuid: 0x{CLASSIC_SERIAL}\n");
    let mut device = ipod(fx.dest.path(), Some(&sysinfo));
    device.facts.usb_device = None;
    sync_ipod(&device, &ipod_request(&fx)).expect("sync");
}

#[test]
fn tracks_an_ipod_cannot_play_are_left_off_and_counted() {
    let mut fx = fixture(3);
    fx.tracks[0].extension = "flac".into();
    fx.tracks[1].sample_rate_hz = 96_000;
    let device = ipod(fx.dest.path(), Some(CLASSIC_SYSINFO));
    let outcome = sync_ipod(&device, &ipod_request(&fx)).expect("sync");
    assert_eq!((outcome.copied, outcome.unplayable), (1, 2));
    assert_eq!(
        sustain_ipod::track_count(&itunesdb(fx.dest.path())),
        Some(1)
    );
}

#[test]
fn the_firmware_event_files_go_before_the_new_catalogue() {
    let fx = fixture(1);
    let device = ipod(fx.dest.path(), Some(CLASSIC_SYSINFO));
    let itunes = fx.dest.path().join("iPod_Control/iTunes");
    std::fs::create_dir_all(&itunes).expect("create the iTunes folder");
    for name in ["Play Counts", "OTGPlaylistInfo", "OTGPlaylistInfo_1"] {
        std::fs::write(itunes.join(name), b"rows").expect("write an event file");
    }
    sync_ipod(&device, &ipod_request(&fx)).expect("sync");
    assert!(!itunes.join("Play Counts").exists());
    assert!(!itunes.join("OTGPlaylistInfo").exists());
    assert!(
        itunes.join("OTGPlaylistInfo_1").exists(),
        "the numbered siblings are the firmware's to drop"
    );
}

#[test]
fn a_cancelled_run_publishes_no_catalogue() {
    let fx = fixture(2);
    let device = ipod(fx.dest.path(), Some(CLASSIC_SYSINFO));
    // Stop once the first track is on the iPod.
    let copied = std::cell::Cell::new(false);
    let outcome = journaled_sync(
        &device,
        &prepared(&ipod_request(&fx)),
        &mut |progress| copied.set(copied.get() || progress.stage == SyncStage::Copying),
        &|| copied.get(),
    )
    .expect("cancelled sync");
    assert!(outcome.cancelled);
    assert!(
        !fx.dest
            .path()
            .join(sustain_ipod::ITUNESDB_RELATIVE_PATH)
            .exists()
    );
    assert!(outcome.catalogue.databases.is_empty());
}

/// `req` prepared with `cover` embedded in every track, or none.
fn prepared_with_cover(req: &SyncRequest, cover: Option<&[u8]>) -> PreparedSyncRequest {
    let mut covers = PreparedIpodCovers::new();
    for _ in &req.tracks {
        covers.push_track(cover);
    }
    PreparedSyncRequest::new(req.clone(), PreparedAssets::Ipod(covers)).expect("prepared")
}

fn artwork_files(dest: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dest.join(sustain_ipod::ARTWORK_DIRECTORY))
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

#[test]
fn a_classic_gets_its_covers_in_three_sizes_beside_their_artwork_db() {
    let fx = fixture(2);
    let device = ipod(fx.dest.path(), Some(CLASSIC_SYSINFO));
    let outcome = journaled_sync(
        &device,
        &prepared_with_cover(&ipod_request(&fx), Some(COVER_PNG)),
        &mut |_| {},
        &|| false,
    )
    .expect("sync");

    assert_eq!(
        artwork_files(fx.dest.path()),
        [
            "ArtworkDB",
            "F1055_1.ithmb",
            "F1060_1.ithmb",
            "F1061_1.ithmb"
        ]
    );
    // Both tracks share the one cover: one image per format.
    let artwork = fx.dest.path().join(sustain_ipod::ARTWORK_DIRECTORY);
    for (name, bytes) in [
        ("F1061_1.ithmb", 55 * 112),
        ("F1055_1.ithmb", 128 * 128 * 2),
        ("F1060_1.ithmb", 320 * 320 * 2),
    ] {
        let len = std::fs::metadata(artwork.join(name))
            .expect("cover file")
            .len();
        assert_eq!(len, bytes, "{name}");
    }
    let recorded: Vec<&str> = outcome
        .catalogue
        .artwork
        .iter()
        .map(DeviceRelativePath::as_str)
        .collect();
    assert_eq!(
        recorded,
        [
            "iPod_Control/Artwork/F1055_1.ithmb",
            "iPod_Control/Artwork/F1060_1.ithmb",
            "iPod_Control/Artwork/F1061_1.ithmb",
        ]
    );
}

#[test]
fn the_cover_files_of_covers_gone_from_the_library_are_removed() {
    let fx = fixture(1);
    let device = ipod(fx.dest.path(), Some(CLASSIC_SYSINFO));
    let first = journaled_sync(
        &device,
        &prepared_with_cover(&ipod_request(&fx), Some(COVER_PNG)),
        &mut |_| {},
        &|| false,
    )
    .expect("first sync");
    let req = SyncRequest {
        device: ipod_request(&fx).device,
        ..resync_request(&fx, DeviceLayout::Ipod, &first, false)
    };
    let second = journaled_sync(
        &device,
        &prepared_with_cover(&req, None),
        &mut |_| {},
        &|| false,
    )
    .expect("second sync");

    assert!(second.catalogue.artwork.is_empty());
    assert_eq!(artwork_files(fx.dest.path()), ["ArtworkDB"]);
}

#[test]
fn an_ipod_without_a_colour_screen_gets_no_artwork() {
    let fx = fixture(1);
    let device = ipod(fx.dest.path(), Some("ModelNumStr: M9282\n"));
    let outcome = journaled_sync(
        &device,
        &prepared_with_cover(&ipod_request(&fx), Some(COVER_PNG)),
        &mut |_| {},
        &|| false,
    )
    .expect("sync");
    assert!(outcome.catalogue.artwork.is_empty());
    assert!(artwork_files(fx.dest.path()).is_empty());
}

#[test]
fn the_plan_counts_the_space_covers_need_beyond_those_on_the_ipod() {
    let fx = fixture(2);
    let device = ipod(fx.dest.path(), Some(CLASSIC_SYSINFO));
    let req = ipod_request(&fx);
    let audio: u64 = fx
        .tracks
        .iter()
        .map(|track| track.source.stat.size_bytes)
        .sum();
    let per_cover = sustain_ipod::Family::Classic.profile().bytes_per_cover();
    // The fixture's two tracks are on two albums.
    assert_eq!(
        plan(&device, &req).expect("plan").bytes_to_copy,
        audio + 2 * per_cover
    );

    let first = journaled_sync(
        &device,
        &prepared_with_cover(&req, Some(COVER_PNG)),
        &mut |_| {},
        &|| false,
    )
    .expect("sync");
    let again = SyncRequest {
        device: req.device.clone(),
        ..resync_request(&fx, DeviceLayout::Ipod, &first, false)
    };
    // One cover is on the iPod already; the audio is too.
    assert_eq!(
        plan(&device, &again).expect("plan").bytes_to_copy,
        per_cover
    );
}
