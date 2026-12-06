// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

use sustain_artwork::validate_encoded_artwork;
use sustain_domain::{PlaylistFolderId, PlaylistItem, PlaylistTree};
use sustain_library_store::LibraryStore;

use crate::{ApplicationRuntime, ApplicationRuntimeError, ApplicationRuntimeResult};

pub(crate) fn ensure_parent_folder_exists(
    library_store: &dyn LibraryStore,
    parent_folder_id: Option<PlaylistFolderId>,
) -> ApplicationRuntimeResult<()> {
    let Some(parent_folder_id) = parent_folder_id else {
        return Ok(());
    };
    let exists = library_store
        .playlist_folder(parent_folder_id)
        .map_err(|_| ApplicationRuntimeError::LibraryStoreFailed)?
        .is_some();
    if exists {
        Ok(())
    } else {
        Err(ApplicationRuntimeError::PlaylistFolderNotFound)
    }
}

/// The items directly in `parent_folder_id`, in the order the user arranged
/// them.
pub(crate) fn siblings_in_folder(
    library_store: &dyn LibraryStore,
    parent_folder_id: Option<PlaylistFolderId>,
) -> ApplicationRuntimeResult<Vec<PlaylistItem>> {
    let folders = library_store
        .playlist_folders()
        .map_err(|_| ApplicationRuntimeError::LibraryStoreFailed)?;
    let playlists = library_store
        .playlists()
        .map_err(|_| ApplicationRuntimeError::LibraryStoreFailed)?;
    let smart_playlists = library_store
        .smart_playlists()
        .map_err(|_| ApplicationRuntimeError::LibraryStoreFailed)?;
    Ok(PlaylistTree::new(&folders, &playlists, &smart_playlists)
        .children(parent_folder_id)
        .iter()
        .map(|node| node.item)
        .collect())
}

pub(crate) fn next_sibling_position(
    library_store: &dyn LibraryStore,
    parent_folder_id: Option<PlaylistFolderId>,
) -> ApplicationRuntimeResult<u32> {
    Ok(siblings_in_folder(library_store, parent_folder_id)?.len() as u32)
}

pub(crate) fn compact_sibling_positions(
    library_store: &dyn LibraryStore,
    parent_folder_id: Option<PlaylistFolderId>,
) -> ApplicationRuntimeResult<()> {
    let siblings = siblings_in_folder(library_store, parent_folder_id)?;
    apply_positions(library_store, &siblings, parent_folder_id)
}

fn apply_positions(
    library_store: &dyn LibraryStore,
    siblings: &[PlaylistItem],
    parent_folder_id: Option<PlaylistFolderId>,
) -> ApplicationRuntimeResult<()> {
    for (index, sibling) in siblings.iter().enumerate() {
        let new_position = index as u32;
        update_item_placement(library_store, *sibling, parent_folder_id, new_position)?;
    }
    Ok(())
}

fn update_item_placement(
    library_store: &dyn LibraryStore,
    item: PlaylistItem,
    parent_folder_id: Option<PlaylistFolderId>,
    position: u32,
) -> ApplicationRuntimeResult<()> {
    match item {
        PlaylistItem::Playlist(playlist_id) => {
            let Some(mut playlist) = library_store
                .playlist(playlist_id)
                .map_err(|_| ApplicationRuntimeError::LibraryStoreFailed)?
            else {
                return Err(ApplicationRuntimeError::PlaylistNotFound);
            };
            if playlist.parent_folder_id != parent_folder_id || playlist.position != position {
                playlist.parent_folder_id = parent_folder_id;
                playlist.position = position;
                library_store
                    .save_playlist(playlist)
                    .map_err(|_| ApplicationRuntimeError::LibraryStoreFailed)?;
            }
        }
        PlaylistItem::SmartPlaylist(smart_playlist_id) => {
            let Some(mut smart) = library_store
                .smart_playlist(smart_playlist_id)
                .map_err(|_| ApplicationRuntimeError::LibraryStoreFailed)?
            else {
                return Err(ApplicationRuntimeError::SmartPlaylistNotFound);
            };
            if smart.parent_folder_id != parent_folder_id || smart.position != position {
                smart.parent_folder_id = parent_folder_id;
                smart.position = position;
                library_store
                    .save_smart_playlist(smart)
                    .map_err(|_| ApplicationRuntimeError::LibraryStoreFailed)?;
            }
        }
        PlaylistItem::Folder(folder_id) => {
            let Some(mut folder) = library_store
                .playlist_folder(folder_id)
                .map_err(|_| ApplicationRuntimeError::LibraryStoreFailed)?
            else {
                return Err(ApplicationRuntimeError::PlaylistFolderNotFound);
            };
            if folder.parent_folder_id != parent_folder_id || folder.position != position {
                folder.parent_folder_id = parent_folder_id;
                folder.position = position;
                library_store
                    .save_playlist_folder(folder)
                    .map_err(|_| ApplicationRuntimeError::LibraryStoreFailed)?;
            }
        }
    }
    Ok(())
}

fn current_parent_of(
    library_store: &dyn LibraryStore,
    item: PlaylistItem,
) -> ApplicationRuntimeResult<Option<PlaylistFolderId>> {
    Ok(match item {
        PlaylistItem::Playlist(playlist_id) => {
            library_store
                .playlist(playlist_id)
                .map_err(|_| ApplicationRuntimeError::LibraryStoreFailed)?
                .ok_or(ApplicationRuntimeError::PlaylistNotFound)?
                .parent_folder_id
        }
        PlaylistItem::SmartPlaylist(smart_playlist_id) => {
            library_store
                .smart_playlist(smart_playlist_id)
                .map_err(|_| ApplicationRuntimeError::LibraryStoreFailed)?
                .ok_or(ApplicationRuntimeError::SmartPlaylistNotFound)?
                .parent_folder_id
        }
        PlaylistItem::Folder(folder_id) => {
            library_store
                .playlist_folder(folder_id)
                .map_err(|_| ApplicationRuntimeError::LibraryStoreFailed)?
                .ok_or(ApplicationRuntimeError::PlaylistFolderNotFound)?
                .parent_folder_id
        }
    })
}

fn folder_is_descendant_of(
    library_store: &dyn LibraryStore,
    candidate: PlaylistFolderId,
    ancestor: PlaylistFolderId,
) -> ApplicationRuntimeResult<bool> {
    let folders = library_store
        .playlist_folders()
        .map_err(|_| ApplicationRuntimeError::LibraryStoreFailed)?;
    let mut current = Some(candidate);
    while let Some(node) = current {
        if node == ancestor {
            return Ok(true);
        }
        current = folders
            .iter()
            .find(|folder| folder.id == node)
            .and_then(|folder| folder.parent_folder_id);
    }
    Ok(false)
}

impl ApplicationRuntime {
    /// The picture the user chose for `item`, as encoded image bytes;
    /// `None` when its header shows its album artwork.
    pub fn playlist_item_picture(
        &self,
        item: PlaylistItem,
    ) -> ApplicationRuntimeResult<Option<Vec<u8>>> {
        self.library_store()?
            .playlist_item_picture(item)
            .map_err(|_| ApplicationRuntimeError::LibraryStoreFailed)
    }

    pub(super) fn set_playlist_item_picture(
        &mut self,
        item: PlaylistItem,
        picture: Option<Vec<u8>>,
    ) -> ApplicationRuntimeResult<()> {
        if let Some(picture) = &picture {
            validate_encoded_artwork(picture)
                .map_err(|_| ApplicationRuntimeError::ArtworkRejected)?;
        }
        let library_store = self.library_store()?;
        // Refuses an item the library no longer holds.
        current_parent_of(library_store, item)?;
        library_store
            .set_playlist_item_picture(item, picture.as_deref())
            .map_err(|_| ApplicationRuntimeError::LibraryStoreFailed)
    }

    pub(super) fn move_playlist_item(
        &mut self,
        item: PlaylistItem,
        target_parent_folder_id: Option<PlaylistFolderId>,
        position: u32,
    ) -> ApplicationRuntimeResult<()> {
        let library_store = self.library_store()?;
        ensure_parent_folder_exists(library_store, target_parent_folder_id)?;

        if let PlaylistItem::Folder(folder_id) = item
            && let Some(target) = target_parent_folder_id
            && folder_is_descendant_of(library_store, target, folder_id)?
        {
            return Err(ApplicationRuntimeError::PlaylistFolderWouldCycle);
        }

        let source_parent = current_parent_of(library_store, item)?;

        if source_parent == target_parent_folder_id {
            let mut siblings = siblings_in_folder(library_store, source_parent)?;
            // `position` is a slot among the siblings as they stand, the
            // item itself included; once the item is lifted out, every slot
            // after its own moves up by one.
            let mut target_index = position as usize;
            if let Some(source_index) = siblings.iter().position(|sibling| *sibling == item) {
                siblings.remove(source_index);
                if source_index < target_index {
                    target_index -= 1;
                }
            }
            let target_index = target_index.min(siblings.len());
            siblings.insert(target_index, item);
            apply_positions(library_store, &siblings, source_parent)?;
        } else {
            let source_siblings: Vec<PlaylistItem> =
                siblings_in_folder(library_store, source_parent)?
                    .into_iter()
                    .filter(|sibling| *sibling != item)
                    .collect();
            apply_positions(library_store, &source_siblings, source_parent)?;

            let mut target_siblings = siblings_in_folder(library_store, target_parent_folder_id)?;
            let target_index = (position as usize).min(target_siblings.len());
            target_siblings.insert(target_index, item);
            apply_positions(library_store, &target_siblings, target_parent_folder_id)?;
        }

        self.reload_playlist_state()
    }
}
