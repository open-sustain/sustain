// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! SQLite `LibraryStore` operations for playlists and playlist folders.

use super::*;

pub(super) fn save_playlist(connection: &mut Connection, playlist: Playlist) -> StoreResult<()> {
    let transaction = connection.transaction().map_err(StoreError::from)?;
    transaction
        .execute(
            r#"
                INSERT INTO playlists (id, name, parent_folder_id, position)
                VALUES (?1, ?2, ?3, ?4)
                ON CONFLICT(id) DO UPDATE SET
                    name = excluded.name,
                    parent_folder_id = excluded.parent_folder_id,
                    position = excluded.position
                "#,
            params![
                playlist.id.get(),
                playlist.name,
                playlist.parent_folder_id.map(PlaylistFolderId::get),
                i64::from(playlist.position),
            ],
        )
        .map_err(StoreError::from)?;
    replace_playlist_entries(&transaction, &playlist)?;

    transaction.commit().map_err(StoreError::from)
}

pub(super) fn replace_playlist_entries(
    connection: &Connection,
    playlist: &Playlist,
) -> StoreResult<()> {
    connection
        .execute(
            "DELETE FROM playlist_entries WHERE playlist_id = ?1",
            params![playlist.id.get()],
        )
        .map_err(StoreError::from)?;

    let mut insert = connection
        .prepare_cached(
            r#"
                INSERT INTO playlist_entries (playlist_id, track_id, position)
                VALUES (?1, ?2, ?3)
                "#,
        )
        .map_err(StoreError::from)?;
    for entry in &playlist.entries {
        insert
            .execute(params![
                entry.playlist_id.get(),
                entry.track_id.get(),
                i64::from(entry.position),
            ])
            .map_err(StoreError::from)?;
    }
    Ok(())
}

pub(super) fn playlist(
    connection: &Connection,
    playlist_id: PlaylistId,
) -> StoreResult<Option<Playlist>> {
    let mut statement = connection
        .prepare("SELECT id, name, parent_folder_id, position FROM playlists WHERE id = ?1")
        .map_err(StoreError::from)?;
    let mut rows = statement
        .query(params![playlist_id.get()])
        .map_err(StoreError::from)?;

    let Some(row) = rows.next().map_err(StoreError::from)? else {
        return Ok(None);
    };
    let id = playlist_id_from_db(row.get(0).map_err(StoreError::from)?)?;
    let name = row.get(1).map_err(StoreError::from)?;
    let parent_folder_id = optional_playlist_folder_id_from_row(row, 2)?;
    let position = u32_from_row(row, 3)?;
    let entries = playlist_entries(connection, id)?;

    Ok(Some(Playlist {
        id,
        name,
        parent_folder_id,
        position,
        entries,
    }))
}

pub(super) fn playlists(connection: &Connection) -> StoreResult<Vec<Playlist>> {
    let mut statement = connection
        .prepare("SELECT id, name, parent_folder_id, position FROM playlists ORDER BY id")
        .map_err(StoreError::from)?;
    let mut rows = statement.query([]).map_err(StoreError::from)?;
    let mut playlists = Vec::new();

    while let Some(row) = rows.next().map_err(StoreError::from)? {
        let id = playlist_id_from_db(row.get(0).map_err(StoreError::from)?)?;
        let name = row.get(1).map_err(StoreError::from)?;
        let parent_folder_id = optional_playlist_folder_id_from_row(row, 2)?;
        let position = u32_from_row(row, 3)?;
        playlists.push(Playlist {
            id,
            name,
            parent_folder_id,
            position,
            entries: playlist_entries(connection, id)?,
        });
    }

    Ok(playlists)
}

pub(super) fn delete_playlist(connection: &Connection, playlist_id: PlaylistId) -> StoreResult<()> {
    connection
        .execute(
            "DELETE FROM playlists WHERE id = ?1",
            params![playlist_id.get()],
        )
        .map(|_| ())
        .map_err(StoreError::from)
}

pub(super) fn save_playlist_folder(
    connection: &Connection,
    folder: PlaylistFolder,
) -> StoreResult<()> {
    connection
        .execute(
            r#"
                INSERT INTO playlist_folders (id, name, parent_folder_id, position)
                VALUES (?1, ?2, ?3, ?4)
                ON CONFLICT(id) DO UPDATE SET
                    name = excluded.name,
                    parent_folder_id = excluded.parent_folder_id,
                    position = excluded.position
                "#,
            params![
                folder.id.get(),
                folder.name,
                folder.parent_folder_id.map(PlaylistFolderId::get),
                i64::from(folder.position),
            ],
        )
        .map(|_| ())
        .map_err(StoreError::from)
}

pub(super) fn playlist_folder(
    connection: &Connection,
    folder_id: PlaylistFolderId,
) -> StoreResult<Option<PlaylistFolder>> {
    let mut statement = connection
        .prepare("SELECT id, name, parent_folder_id, position FROM playlist_folders WHERE id = ?1")
        .map_err(StoreError::from)?;
    let mut rows = statement
        .query(params![folder_id.get()])
        .map_err(StoreError::from)?;

    let Some(row) = rows.next().map_err(StoreError::from)? else {
        return Ok(None);
    };
    Ok(Some(playlist_folder_from_row(row)?))
}

pub(super) fn playlist_folders(connection: &Connection) -> StoreResult<Vec<PlaylistFolder>> {
    let mut statement = connection
        .prepare("SELECT id, name, parent_folder_id, position FROM playlist_folders ORDER BY id")
        .map_err(StoreError::from)?;
    let mut rows = statement.query([]).map_err(StoreError::from)?;
    let mut folders = Vec::new();

    while let Some(row) = rows.next().map_err(StoreError::from)? {
        folders.push(playlist_folder_from_row(row)?);
    }

    Ok(folders)
}

pub(super) fn delete_playlist_folder(
    connection: &Connection,
    folder_id: PlaylistFolderId,
) -> StoreResult<()> {
    connection
        .execute(
            "DELETE FROM playlist_folders WHERE id = ?1",
            params![folder_id.get()],
        )
        .map(|_| ())
        .map_err(StoreError::from)
}

/// The column of `playlist_item_pictures` naming an item of `item`'s kind,
/// and the item's id.
fn picture_owner(item: PlaylistItem) -> (&'static str, i64) {
    match item {
        PlaylistItem::Playlist(id) => ("playlist_id", id.get()),
        PlaylistItem::SmartPlaylist(id) => ("smart_playlist_id", id.get()),
        PlaylistItem::Folder(id) => ("playlist_folder_id", id.get()),
    }
}

pub(super) fn playlist_item_picture(
    connection: &Connection,
    item: PlaylistItem,
) -> StoreResult<Option<Vec<u8>>> {
    let (column, id) = picture_owner(item);
    connection
        .query_row(
            &format!("SELECT image FROM playlist_item_pictures WHERE {column} = ?1"),
            params![id],
            |row| row.get(0),
        )
        .optional()
        .map_err(StoreError::from)
}

/// Keep `picture` as `item`'s, replacing any it had, or drop its picture
/// when `None`. A picture for an item the library no longer holds is
/// refused by the foreign key.
pub(super) fn set_playlist_item_picture(
    connection: &mut Connection,
    item: PlaylistItem,
    picture: Option<&[u8]>,
) -> StoreResult<()> {
    let (column, id) = picture_owner(item);
    let transaction = connection.transaction().map_err(StoreError::from)?;
    transaction
        .execute(
            &format!("DELETE FROM playlist_item_pictures WHERE {column} = ?1"),
            params![id],
        )
        .map_err(StoreError::from)?;
    if let Some(picture) = picture {
        transaction
            .execute(
                &format!("INSERT INTO playlist_item_pictures ({column}, image) VALUES (?1, ?2)"),
                params![id, picture],
            )
            .map_err(StoreError::from)?;
    }
    transaction.commit().map_err(StoreError::from)
}
