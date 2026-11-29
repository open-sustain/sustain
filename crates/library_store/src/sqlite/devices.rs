// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! SQLite `LibraryStore` operations for device sync: per-device config,
//! the ticked-playlist selection, and the on-device manifest.

use super::*;
use sustain_domain::{
    AnlzRecord, CatalogueDatabase, CatalogueRecord, DeviceKind, DeviceLayout, DeviceRelativePath,
    FilesPerFolderCap, PlaylistItem, SyncDevice, SyncDeviceId, SyncManifestEntry,
};

pub(super) fn save_sync_device(connection: &Connection, device: &SyncDevice) -> StoreResult<()> {
    connection
        .execute(
            r#"
                INSERT INTO sync_devices
                    (id, label, kind, layout, sub_path, files_per_folder_cap,
                     sync_entire_library, volume_id)
                VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                ON CONFLICT(id) DO UPDATE SET
                    label = excluded.label,
                    kind = excluded.kind,
                    layout = excluded.layout,
                    sub_path = excluded.sub_path,
                    files_per_folder_cap = excluded.files_per_folder_cap,
                    sync_entire_library = excluded.sync_entire_library,
                    volume_id = excluded.volume_id
                "#,
            params![
                device.id.as_str(),
                device.label,
                device.kind.as_db(),
                device.layout.as_db(),
                device.sub_path.as_str(),
                device.files_per_folder_cap.as_db(),
                device.sync_entire_library,
                device.volume_id,
            ],
        )
        .map(|_| ())
        .map_err(StoreError::from)
}

pub(super) fn sync_device(
    connection: &Connection,
    id: &SyncDeviceId,
) -> StoreResult<Option<SyncDevice>> {
    let mut statement = connection
        .prepare(
            "SELECT id, label, kind, layout, sub_path, files_per_folder_cap, \
             sync_entire_library, volume_id \
             FROM sync_devices WHERE id = ?1",
        )
        .map_err(StoreError::from)?;
    let mut rows = statement
        .query(params![id.as_str()])
        .map_err(StoreError::from)?;
    let Some(row) = rows.next().map_err(StoreError::from)? else {
        return Ok(None);
    };
    Ok(Some(device_from_row(row)?))
}

pub(super) fn sync_devices(connection: &Connection) -> StoreResult<Vec<SyncDevice>> {
    let mut statement = connection
        .prepare(
            "SELECT id, label, kind, layout, sub_path, files_per_folder_cap, \
             sync_entire_library, volume_id \
             FROM sync_devices ORDER BY label, id",
        )
        .map_err(StoreError::from)?;
    let mut rows = statement.query([]).map_err(StoreError::from)?;
    let mut devices = Vec::new();
    while let Some(row) = rows.next().map_err(StoreError::from)? {
        devices.push(device_from_row(row)?);
    }
    Ok(devices)
}

pub(super) fn delete_sync_device(connection: &Connection, id: &SyncDeviceId) -> StoreResult<()> {
    // The selection and manifest rows cascade via their foreign keys.
    connection
        .execute(
            "DELETE FROM sync_devices WHERE id = ?1",
            params![id.as_str()],
        )
        .map(|_| ())
        .map_err(StoreError::from)
}

pub(super) fn save_device_selection(
    connection: &mut Connection,
    id: &SyncDeviceId,
    selection: &[PlaylistItem],
) -> StoreResult<()> {
    let transaction = connection.transaction().map_err(StoreError::from)?;
    transaction
        .execute(
            "DELETE FROM sync_device_playlists WHERE device_id = ?1",
            params![id.as_str()],
        )
        .map_err(StoreError::from)?;
    for (position, item) in selection.iter().enumerate() {
        let Some((kind, item_id)) = selection_columns(*item) else {
            continue; // folders are not selectable for sync
        };
        transaction
            .execute(
                "INSERT OR REPLACE INTO sync_device_playlists \
                 (device_id, item_kind, item_id, position) VALUES (?1, ?2, ?3, ?4)",
                params![id.as_str(), kind, item_id, position as i64],
            )
            .map_err(StoreError::from)?;
    }
    transaction.commit().map_err(StoreError::from)
}

pub(super) fn device_selection(
    connection: &Connection,
    id: &SyncDeviceId,
) -> StoreResult<Vec<PlaylistItem>> {
    let mut statement = connection
        .prepare(
            "SELECT item_kind, item_id FROM sync_device_playlists \
             WHERE device_id = ?1 ORDER BY position",
        )
        .map_err(StoreError::from)?;
    let mut rows = statement
        .query(params![id.as_str()])
        .map_err(StoreError::from)?;
    let mut selection = Vec::new();
    while let Some(row) = rows.next().map_err(StoreError::from)? {
        let kind: i64 = row.get(0).map_err(StoreError::from)?;
        let item_id: i64 = row.get(1).map_err(StoreError::from)?;
        selection.push(selection_from_columns(kind, item_id)?);
    }
    Ok(selection)
}

pub(super) fn save_device_artist_selection(
    connection: &mut Connection,
    id: &SyncDeviceId,
    artists: &[String],
) -> StoreResult<()> {
    let transaction = connection.transaction().map_err(StoreError::from)?;
    transaction
        .execute(
            "DELETE FROM sync_device_artists WHERE device_id = ?1",
            params![id.as_str()],
        )
        .map_err(StoreError::from)?;
    for (position, artist) in artists.iter().enumerate() {
        let artist = artist.trim();
        if artist.is_empty() {
            continue;
        }
        transaction
            .execute(
                "INSERT OR REPLACE INTO sync_device_artists \
                 (device_id, artist, position) VALUES (?1, ?2, ?3)",
                params![id.as_str(), artist, position as i64],
            )
            .map_err(StoreError::from)?;
    }
    transaction.commit().map_err(StoreError::from)
}

pub(super) fn device_artist_selection(
    connection: &Connection,
    id: &SyncDeviceId,
) -> StoreResult<Vec<String>> {
    let mut statement = connection
        .prepare(
            "SELECT artist FROM sync_device_artists \
             WHERE device_id = ?1 ORDER BY position",
        )
        .map_err(StoreError::from)?;
    let mut rows = statement
        .query(params![id.as_str()])
        .map_err(StoreError::from)?;
    let mut artists = Vec::new();
    while let Some(row) = rows.next().map_err(StoreError::from)? {
        artists.push(row.get(0).map_err(StoreError::from)?);
    }
    Ok(artists)
}

pub(super) fn save_device_manifest(
    connection: &mut Connection,
    id: &SyncDeviceId,
    entries: &[SyncManifestEntry],
) -> StoreResult<()> {
    let transaction = connection.transaction().map_err(StoreError::from)?;
    transaction
        .execute(
            "DELETE FROM sync_manifest WHERE device_id = ?1",
            params![id.as_str()],
        )
        .map_err(StoreError::from)?;
    {
        // Plain INSERT, not INSERT OR REPLACE: the device's rows were just
        // cleared, so a primary-key conflict here can only mean two entries
        // share one on-device path — a planner bug the sync engine now
        // rejects before it gets here. Failing loudly beats silently
        // collapsing the overwrite evidence (#99).
        let mut insert = transaction
            .prepare_cached(
                "INSERT INTO sync_manifest \
                 (device_id, track_id, on_device_path, fingerprint, anlz_path, anlz_digest) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )
            .map_err(StoreError::from)?;
        for entry in entries {
            insert
                .execute(params![
                    id.as_str(),
                    entry.track_id.get(),
                    entry.on_device_path.as_str(),
                    entry.fingerprint,
                    entry.anlz.as_ref().map(|anlz| anlz.dat_path.as_str()),
                    entry.anlz.as_ref().map(|anlz| anlz.digest.as_str()),
                ])
                .map_err(StoreError::from)?;
        }
    }
    transaction.commit().map_err(StoreError::from)
}

pub(super) fn record_device_manifest_entry(
    connection: &Connection,
    id: &SyncDeviceId,
    entry: &SyncManifestEntry,
) -> StoreResult<()> {
    connection
        .prepare_cached(
            "INSERT INTO sync_manifest \
             (device_id, track_id, on_device_path, fingerprint, anlz_path, anlz_digest) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6) \
             ON CONFLICT (device_id, on_device_path) DO UPDATE SET \
             track_id = excluded.track_id, fingerprint = excluded.fingerprint, \
             anlz_path = excluded.anlz_path, anlz_digest = excluded.anlz_digest",
        )
        .and_then(|mut upsert| {
            upsert.execute(params![
                id.as_str(),
                entry.track_id.get(),
                entry.on_device_path.as_str(),
                entry.fingerprint,
                entry.anlz.as_ref().map(|anlz| anlz.dat_path.as_str()),
                entry.anlz.as_ref().map(|anlz| anlz.digest.as_str()),
            ])
        })
        .map(|_| ())
        .map_err(StoreError::from)
}

pub(super) fn forget_device_manifest_entry(
    connection: &Connection,
    id: &SyncDeviceId,
    path: &DeviceRelativePath,
) -> StoreResult<()> {
    connection
        .prepare_cached("DELETE FROM sync_manifest WHERE device_id = ?1 AND on_device_path = ?2")
        .and_then(|mut delete| delete.execute(params![id.as_str(), path.as_str()]))
        .map(|_| ())
        .map_err(StoreError::from)
}

pub(super) fn device_manifest(
    connection: &Connection,
    id: &SyncDeviceId,
) -> StoreResult<Vec<SyncManifestEntry>> {
    let mut statement = connection
        .prepare(
            "SELECT track_id, on_device_path, fingerprint, anlz_path, anlz_digest \
             FROM sync_manifest WHERE device_id = ?1 ORDER BY on_device_path",
        )
        .map_err(StoreError::from)?;
    let mut rows = statement
        .query(params![id.as_str()])
        .map_err(StoreError::from)?;
    let mut entries = Vec::new();
    while let Some(row) = rows.next().map_err(StoreError::from)? {
        let raw_id: i64 = row.get(0).map_err(StoreError::from)?;
        let track_id = TrackId::new(raw_id).ok_or(StoreError::InvalidStoredId(raw_id))?;
        let raw_on_device_path: String = row.get(1).map_err(StoreError::from)?;
        let on_device_path =
            DeviceRelativePath::new(raw_on_device_path.clone()).ok_or_else(|| {
                StoreError::InvalidStoredEnum(format!("device manifest path: {raw_on_device_path}"))
            })?;
        let fingerprint = row.get(2).map_err(StoreError::from)?;
        let raw_anlz_path: Option<String> = row.get(3).map_err(StoreError::from)?;
        let anlz_digest: Option<String> = row.get(4).map_err(StoreError::from)?;
        let anlz = match (raw_anlz_path, anlz_digest) {
            (Some(raw_path), Some(digest)) => {
                let dat_path = DeviceRelativePath::new(raw_path.clone()).ok_or_else(|| {
                    StoreError::InvalidStoredEnum(format!("device manifest anlz path: {raw_path}"))
                })?;
                Some(AnlzRecord { dat_path, digest })
            }
            (None, None) => None,
            (path, _) => {
                return Err(StoreError::InvalidStoredEnum(format!(
                    "device manifest anlz record without {}: {on_device_path}",
                    if path.is_some() { "digest" } else { "path" }
                )));
            }
        };
        entries.push(SyncManifestEntry {
            track_id,
            on_device_path,
            fingerprint,
            anlz,
        });
    }
    Ok(entries)
}

pub(super) fn save_device_playlist_files(
    connection: &mut Connection,
    id: &SyncDeviceId,
    paths: &[DeviceRelativePath],
) -> StoreResult<()> {
    let transaction = connection.transaction().map_err(StoreError::from)?;
    transaction
        .execute(
            "DELETE FROM sync_playlist_files WHERE device_id = ?1",
            params![id.as_str()],
        )
        .map_err(StoreError::from)?;
    {
        let mut insert = transaction
            .prepare_cached(
                "INSERT INTO sync_playlist_files (device_id, on_device_path) VALUES (?1, ?2)",
            )
            .map_err(StoreError::from)?;
        for path in paths {
            insert
                .execute(params![id.as_str(), path.as_str()])
                .map_err(StoreError::from)?;
        }
    }
    transaction.commit().map_err(StoreError::from)
}

pub(super) fn device_playlist_files(
    connection: &Connection,
    id: &SyncDeviceId,
) -> StoreResult<Vec<DeviceRelativePath>> {
    let mut statement = connection
        .prepare(
            "SELECT on_device_path FROM sync_playlist_files \
             WHERE device_id = ?1 ORDER BY on_device_path",
        )
        .map_err(StoreError::from)?;
    let mut rows = statement
        .query(params![id.as_str()])
        .map_err(StoreError::from)?;
    let mut paths = Vec::new();
    while let Some(row) = rows.next().map_err(StoreError::from)? {
        let raw: String = row.get(0).map_err(StoreError::from)?;
        let path = DeviceRelativePath::new(raw.clone()).ok_or_else(|| {
            StoreError::InvalidStoredEnum(format!("device playlist file path: {raw}"))
        })?;
        paths.push(path);
    }
    Ok(paths)
}

pub(super) fn save_device_catalogue(
    connection: &mut Connection,
    id: &SyncDeviceId,
    record: &CatalogueRecord,
) -> StoreResult<()> {
    let transaction = connection.transaction().map_err(StoreError::from)?;
    for table in ["sync_catalogue_databases", "sync_catalogue_artwork"] {
        transaction
            .execute(
                &format!("DELETE FROM {table} WHERE device_id = ?1"),
                params![id.as_str()],
            )
            .map_err(StoreError::from)?;
    }
    {
        let mut insert = transaction
            .prepare_cached(
                "INSERT INTO sync_catalogue_databases (device_id, size_bytes, sha256) \
                 VALUES (?1, ?2, ?3)",
            )
            .map_err(StoreError::from)?;
        for database in &record.databases {
            let size_bytes = i64::try_from(database.size_bytes).map_err(|_| {
                StoreError::InvalidStoredEnum(format!(
                    "device Pioneer database size: {}",
                    database.size_bytes
                ))
            })?;
            insert
                .execute(params![id.as_str(), size_bytes, database.sha256])
                .map_err(StoreError::from)?;
        }
        let mut insert = transaction
            .prepare_cached(
                "INSERT INTO sync_catalogue_artwork (device_id, on_device_path) VALUES (?1, ?2)",
            )
            .map_err(StoreError::from)?;
        for path in &record.artwork {
            insert
                .execute(params![id.as_str(), path.as_str()])
                .map_err(StoreError::from)?;
        }
    }
    transaction.commit().map_err(StoreError::from)
}

pub(super) fn device_catalogue(
    connection: &Connection,
    id: &SyncDeviceId,
) -> StoreResult<CatalogueRecord> {
    let mut statement = connection
        .prepare("SELECT size_bytes, sha256 FROM sync_catalogue_databases WHERE device_id = ?1")
        .map_err(StoreError::from)?;
    let mut rows = statement
        .query(params![id.as_str()])
        .map_err(StoreError::from)?;
    let mut databases = BTreeSet::new();
    while let Some(row) = rows.next().map_err(StoreError::from)? {
        let size_bytes: i64 = row.get(0).map_err(StoreError::from)?;
        databases.insert(CatalogueDatabase {
            size_bytes: u64::try_from(size_bytes).map_err(|_| {
                StoreError::InvalidStoredEnum(format!("device Pioneer database size: {size_bytes}"))
            })?,
            sha256: row.get(1).map_err(StoreError::from)?,
        });
    }
    let mut statement = connection
        .prepare(
            "SELECT on_device_path FROM sync_catalogue_artwork \
             WHERE device_id = ?1 ORDER BY on_device_path",
        )
        .map_err(StoreError::from)?;
    let mut rows = statement
        .query(params![id.as_str()])
        .map_err(StoreError::from)?;
    let mut artwork = BTreeSet::new();
    while let Some(row) = rows.next().map_err(StoreError::from)? {
        let raw: String = row.get(0).map_err(StoreError::from)?;
        let path = DeviceRelativePath::new(raw.clone()).ok_or_else(|| {
            StoreError::InvalidStoredEnum(format!("device Pioneer artwork path: {raw}"))
        })?;
        artwork.insert(path);
    }
    Ok(CatalogueRecord { databases, artwork })
}

fn device_from_row(row: &rusqlite::Row<'_>) -> StoreResult<SyncDevice> {
    let id_text: String = row.get(0).map_err(StoreError::from)?;
    let id = SyncDeviceId::new(id_text.clone()).ok_or(StoreError::InvalidStoredEnum(format!(
        "device id: {id_text}"
    )))?;
    let label = row.get(1).map_err(StoreError::from)?;
    let kind = DeviceKind::from_db(row.get(2).map_err(StoreError::from)?)
        .ok_or_else(|| StoreError::InvalidStoredEnum("device kind".to_owned()))?;
    let layout = DeviceLayout::from_db(row.get(3).map_err(StoreError::from)?)
        .ok_or_else(|| StoreError::InvalidStoredEnum("device layout".to_owned()))?;
    let raw_sub_path: String = row.get(4).map_err(StoreError::from)?;
    let sub_path = DeviceRelativePath::new(raw_sub_path.clone())
        .ok_or_else(|| StoreError::InvalidStoredEnum(format!("device sub-path: {raw_sub_path}")))?;
    let files_per_folder_cap = FilesPerFolderCap::from_db(row.get(5).map_err(StoreError::from)?)
        .ok_or_else(|| StoreError::InvalidStoredEnum("files-per-folder cap".to_owned()))?;
    let sync_entire_library = row.get(6).map_err(StoreError::from)?;
    let volume_id = optional_string(row, 7)?;
    Ok(SyncDevice {
        id,
        label,
        kind,
        layout,
        sub_path,
        files_per_folder_cap,
        sync_entire_library,
        volume_id,
    })
}

fn selection_columns(item: PlaylistItem) -> Option<(i64, i64)> {
    match item {
        PlaylistItem::Playlist(id) => Some((0, id.get())),
        PlaylistItem::SmartPlaylist(id) => Some((1, id.get())),
        PlaylistItem::Folder(_) => None,
    }
}

fn selection_from_columns(kind: i64, item_id: i64) -> StoreResult<PlaylistItem> {
    match kind {
        0 => PlaylistId::new(item_id)
            .map(PlaylistItem::Playlist)
            .ok_or(StoreError::InvalidStoredId(item_id)),
        1 => SmartPlaylistId::new(item_id)
            .map(PlaylistItem::SmartPlaylist)
            .ok_or(StoreError::InvalidStoredId(item_id)),
        other => Err(StoreError::InvalidStoredEnum(format!(
            "selection item kind: {other}"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use crate::{LibraryStore, SqliteLibraryStore, StoreError};
    use sustain_domain::{
        AnlzRecord, CatalogueRecord, DeviceKind, DeviceLayout, DeviceRelativePath,
        FilesPerFolderCap, PlaylistId, PlaylistItem, SmartPlaylistId, SyncDevice, SyncDeviceId,
        SyncManifestEntry, TrackId,
    };

    fn device_path(path: &str) -> DeviceRelativePath {
        DeviceRelativePath::new(path).expect("safe device-relative path")
    }

    fn device(id: &str) -> SyncDevice {
        SyncDevice {
            id: SyncDeviceId::new(id).expect("id"),
            label: "My USB".into(),
            kind: DeviceKind::UsbDrive,
            layout: DeviceLayout::Pioneer,
            sub_path: DeviceRelativePath::root(),
            files_per_folder_cap: FilesPerFolderCap::N128,
            sync_entire_library: true,
            volume_id: Some("VOL-1".into()),
        }
    }

    #[test]
    fn device_round_trips() {
        let store = SqliteLibraryStore::open_in_memory().expect("store");
        let d = device("dev-a");
        store.save_sync_device(&d).expect("save");
        let loaded = store.sync_device(&d.id).expect("load").expect("present");
        assert_eq!(loaded, d);
        assert_eq!(store.sync_devices().expect("list"), vec![d.clone()]);

        // Upsert updates in place.
        let mut updated = d.clone();
        updated.label = "Renamed".into();
        updated.layout = DeviceLayout::M3u;
        store.save_sync_device(&updated).expect("upsert");
        assert_eq!(store.sync_device(&d.id).expect("load"), Some(updated));
    }

    #[test]
    fn selection_round_trips_in_order() {
        let store = SqliteLibraryStore::open_in_memory().expect("store");
        let d = device("dev-b");
        store.save_sync_device(&d).expect("save");
        let selection = vec![
            PlaylistItem::SmartPlaylist(SmartPlaylistId::new(5).expect("id")),
            PlaylistItem::Playlist(PlaylistId::new(2).expect("id")),
        ];
        store
            .save_device_selection(&d.id, &selection)
            .expect("save sel");
        assert_eq!(store.device_selection(&d.id).expect("load sel"), selection);

        // Replacement semantics.
        let next = vec![PlaylistItem::Playlist(PlaylistId::new(9).expect("id"))];
        store
            .save_device_selection(&d.id, &next)
            .expect("replace sel");
        assert_eq!(store.device_selection(&d.id).expect("load"), next);
    }

    #[test]
    fn artist_selection_round_trips_in_order() {
        let store = SqliteLibraryStore::open_in_memory().expect("store");
        let d = device("dev-artists");
        store.save_sync_device(&d).expect("save");
        let artists = vec![
            "Aphex Twin".to_owned(),
            "Bałdych & Herman Duo Art".to_owned(),
        ];
        store
            .save_device_artist_selection(&d.id, &artists)
            .expect("save artist selection");
        assert_eq!(
            store
                .device_artist_selection(&d.id)
                .expect("load artist selection"),
            artists
        );

        let next = vec!["Nala Sinephro".to_owned()];
        store
            .save_device_artist_selection(&d.id, &next)
            .expect("replace artist selection");
        assert_eq!(store.device_artist_selection(&d.id).expect("load"), next);
    }

    #[test]
    fn manifest_round_trips() {
        let store = SqliteLibraryStore::open_in_memory().expect("store");
        let d = device("dev-c");
        store.save_sync_device(&d).expect("save");
        let entries = vec![
            SyncManifestEntry {
                track_id: TrackId::new(1).expect("id"),
                on_device_path: device_path("Contents/A/B/1.mp3"),
                fingerprint: "fp1".into(),
                anlz: Some(AnlzRecord {
                    dat_path: device_path("PIONEER/USBANLZ/P051/0001D603/ANLZ0001.DAT"),
                    digest: "ab12".into(),
                }),
            },
            SyncManifestEntry {
                track_id: TrackId::new(2).expect("id"),
                on_device_path: device_path("Contents/A/B/2.mp3"),
                fingerprint: "fp2".into(),
                anlz: None,
            },
        ];
        store
            .save_device_manifest(&d.id, &entries)
            .expect("save manifest");
        assert_eq!(store.device_manifest(&d.id).expect("load"), entries);
    }

    #[test]
    fn manifest_entries_are_recorded_and_forgotten_one_by_one() {
        let store = SqliteLibraryStore::open_in_memory().expect("store");
        let d = device("dev-journal");
        store.save_sync_device(&d).expect("save");
        let entry = |track: i64, path: &str, fingerprint: &str| SyncManifestEntry {
            track_id: TrackId::new(track).expect("id"),
            on_device_path: device_path(path),
            fingerprint: fingerprint.into(),
            anlz: None,
        };
        store
            .save_device_manifest(&d.id, &[entry(1, "a.mp3", "fp1"), entry(2, "b.mp3", "fp2")])
            .expect("save manifest");

        // A rewritten file replaces what was known at its path, and a new
        // one joins the rest.
        let rewritten = SyncManifestEntry {
            anlz: Some(AnlzRecord {
                dat_path: device_path("PIONEER/USBANLZ/P051/0001D603/ANLZ0001.DAT"),
                digest: "ab12".into(),
            }),
            ..entry(3, "a.mp3", "fp3")
        };
        store
            .record_device_manifest_entry(&d.id, &rewritten)
            .expect("record a rewrite");
        store
            .record_device_manifest_entry(&d.id, &entry(4, "c.mp3", "fp4"))
            .expect("record a copy");
        store
            .forget_device_manifest_entry(&d.id, &device_path("b.mp3"))
            .expect("forget a removal");
        store
            .forget_device_manifest_entry(&d.id, &device_path("never-there.mp3"))
            .expect("forgetting an unknown path is no change");

        assert_eq!(
            store.device_manifest(&d.id).expect("load"),
            vec![rewritten, entry(4, "c.mp3", "fp4")]
        );
    }

    #[test]
    fn playlist_files_are_saved_in_place_of_the_last_record() {
        let store = SqliteLibraryStore::open_in_memory().expect("store");
        let d = device("dev-playlists");
        store.save_sync_device(&d).expect("save");
        let other = device("dev-other");
        store.save_sync_device(&other).expect("save other");
        store
            .save_device_playlist_files(&other.id, &[device_path("Other.m3u8")])
            .expect("save other record");
        assert!(store.device_playlist_files(&d.id).expect("load").is_empty());

        store
            .save_device_playlist_files(
                &d.id,
                &[device_path("Mix.m3u8"), device_path("Chill.m3u8")],
            )
            .expect("save");
        store
            .save_device_playlist_files(&d.id, &[device_path("Music/Mix.m3u8")])
            .expect("replace");

        assert_eq!(
            store.device_playlist_files(&d.id).expect("load"),
            vec![device_path("Music/Mix.m3u8")]
        );
        assert_eq!(
            store.device_playlist_files(&other.id).expect("load other"),
            vec![device_path("Other.m3u8")]
        );
        store.delete_sync_device(&d.id).expect("delete");
        assert!(store.device_playlist_files(&d.id).expect("load").is_empty());
    }

    #[test]
    fn a_catalogue_record_is_saved_in_place_of_the_last_one() {
        let store = SqliteLibraryStore::open_in_memory().expect("store");
        let d = device("dev-pioneer");
        store.save_sync_device(&d).expect("save");
        let other = device("dev-other");
        store.save_sync_device(&other).expect("save other");
        let record = |databases: &[&str], artwork: &[&str]| CatalogueRecord {
            databases: databases
                .iter()
                .zip(1_u64..)
                .map(|(digest, size_bytes)| sustain_domain::CatalogueDatabase {
                    size_bytes,
                    sha256: (*digest).to_owned(),
                })
                .collect(),
            artwork: artwork.iter().map(|path| device_path(path)).collect(),
        };
        let other_record = record(&["other"], &["PIONEER/Artwork/00001/a1.jpg"]);
        store
            .save_device_catalogue(&other.id, &other_record)
            .expect("save other record");
        assert_eq!(
            store.device_catalogue(&d.id).expect("load"),
            CatalogueRecord::default()
        );

        // While a sync publishes a new database, both digests are recorded.
        let publishing = record(
            &["first", "second"],
            &[
                "PIONEER/Artwork/00001/a2.jpg",
                "PIONEER/Artwork/00001/a1.jpg",
            ],
        );
        store
            .save_device_catalogue(&d.id, &publishing)
            .expect("save");
        assert_eq!(store.device_catalogue(&d.id).expect("load"), publishing);
        let published = record(&["second"], &["PIONEER/Artwork/00001/a3.jpg"]);
        store
            .save_device_catalogue(&d.id, &published)
            .expect("replace");
        assert_eq!(store.device_catalogue(&d.id).expect("load"), published);
        assert_eq!(
            store.device_catalogue(&other.id).expect("load other"),
            other_record
        );

        // Deleting a device forgets its record, in both tables.
        store.delete_sync_device(&d.id).expect("delete");
        let connection = store.connection_guard().expect("connection");
        for table in ["sync_catalogue_databases", "sync_catalogue_artwork"] {
            let rows: i64 = connection
                .query_row(
                    &format!("SELECT COUNT(*) FROM {table} WHERE device_id = ?1"),
                    rusqlite::params![d.id.as_str()],
                    |row| row.get(0),
                )
                .expect("count");
            assert_eq!(rows, 0, "{table}");
        }
    }

    #[test]
    fn delete_cascades_selection_and_manifest() {
        let store = SqliteLibraryStore::open_in_memory().expect("store");
        let d = device("dev-d");
        store.save_sync_device(&d).expect("save");
        store
            .save_device_selection(
                &d.id,
                &[PlaylistItem::Playlist(PlaylistId::new(1).expect("id"))],
            )
            .expect("sel");
        store
            .save_device_artist_selection(&d.id, &["Artist".to_owned()])
            .expect("artists");
        store
            .save_device_manifest(
                &d.id,
                &[SyncManifestEntry {
                    track_id: TrackId::new(1).expect("id"),
                    on_device_path: device_path("x"),
                    fingerprint: "f".into(),
                    anlz: None,
                }],
            )
            .expect("manifest");

        store.delete_sync_device(&d.id).expect("delete");
        assert_eq!(store.sync_device(&d.id).expect("load"), None);
        assert!(store.device_selection(&d.id).expect("sel").is_empty());
        assert!(
            store
                .device_artist_selection(&d.id)
                .expect("artists")
                .is_empty()
        );
        assert!(store.device_manifest(&d.id).expect("manifest").is_empty());
    }

    #[test]
    fn unsafe_persisted_device_sub_path_is_rejected() {
        let store = SqliteLibraryStore::open_in_memory().expect("store");
        let d = device("dev-unsafe-config");
        store.save_sync_device(&d).expect("save");
        store
            .connection_guard()
            .expect("connection")
            .execute(
                "UPDATE sync_devices SET sub_path = '../host' WHERE id = ?1",
                rusqlite::params![d.id.as_str()],
            )
            .expect("inject unsafe sub-path");

        assert!(matches!(
            store.sync_device(&d.id),
            Err(StoreError::InvalidStoredEnum(message))
                if message == "device sub-path: ../host"
        ));
    }

    #[test]
    fn unsafe_persisted_manifest_path_is_rejected() {
        let store = SqliteLibraryStore::open_in_memory().expect("store");
        let d = device("dev-unsafe-manifest");
        store.save_sync_device(&d).expect("save");
        store
            .connection_guard()
            .expect("connection")
            .execute(
                "INSERT INTO sync_manifest \
                 (device_id, track_id, on_device_path, fingerprint) \
                 VALUES (?1, 1, '../../host-file', 'fp')",
                rusqlite::params![d.id.as_str()],
            )
            .expect("inject unsafe manifest");

        assert!(matches!(
            store.device_manifest(&d.id),
            Err(StoreError::InvalidStoredEnum(message))
                if message == "device manifest path: ../../host-file"
        ));
    }

    #[test]
    fn unsafe_persisted_manifest_anlz_path_is_rejected() {
        let store = SqliteLibraryStore::open_in_memory().expect("store");
        let d = device("dev-unsafe-anlz");
        store.save_sync_device(&d).expect("save");
        store
            .connection_guard()
            .expect("connection")
            .execute(
                "INSERT INTO sync_manifest \
                 (device_id, track_id, on_device_path, fingerprint, anlz_path, anlz_digest) \
                 VALUES (?1, 1, 'Contents/a.mp3', 'fp', '../host.DAT', 'ab')",
                rusqlite::params![d.id.as_str()],
            )
            .expect("inject unsafe anlz path");

        assert!(matches!(
            store.device_manifest(&d.id),
            Err(StoreError::InvalidStoredEnum(message))
                if message == "device manifest anlz path: ../host.DAT"
        ));
    }
}
