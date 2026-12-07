// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
    thread,
};

use sustain_library_store::LibraryStore;

use crate::{
    ApplicationRuntimeError, ApplicationRuntimeResult, Playlist, PlaylistFolder,
    SMART_SHUFFLE_INDEX_SCHEMA_VERSION, SearchIndex, SmartPlaylist, SmartShuffleIndex, Track,
    TrackId, TrackPlaybackOptions,
    library_root_check::{AvailabilityAtOpen, settle_availability_at_open},
};

/// Track-sized runtime state loaded after the GTK shell reaches first idle.
///
/// Keeping the index beside the tracks makes snapshot adoption O(1) on the
/// main thread. The worker also restores Smart Shuffle's persisted blob:
/// decoding that blob scales with the indexed library and therefore belongs
/// outside the cold-start path too, and so does checking the tracks against
/// the library root when a check of it is still due.
pub struct LibraryHydrationSnapshot {
    pub(crate) tracks: Vec<Track>,
    pub(crate) track_playback_options: HashMap<TrackId, TrackPlaybackOptions>,
    pub(crate) search_index: SearchIndex,
    pub(crate) playlists: Vec<Playlist>,
    pub(crate) playlist_folders: Vec<PlaylistFolder>,
    pub(crate) smart_playlists: Vec<SmartPlaylist>,
    pub(crate) smart_shuffle_index: Option<SmartShuffleIndex>,
    pub(crate) checked_library_root: Option<PathBuf>,
    pub(crate) availability_at_open: AvailabilityAtOpen,
    availability_check_elapsed: std::time::Duration,
}

impl LibraryHydrationSnapshot {
    /// How long checking the tracks against the library root took, for
    /// the startup profile: no time unless a check was due.
    pub fn availability_check_elapsed(&self) -> std::time::Duration {
        self.availability_check_elapsed
    }
}

/// One-shot worker owned by [`crate::ApplicationRuntime`].
///
/// The result channel exists before the thread starts so the GTK shell can
/// install its main-loop consumer while building the window, then start the
/// actual SQLite load from the post-first-idle hook.
pub(crate) struct LibraryHydrationWorker {
    result_tx: async_channel::Sender<ApplicationRuntimeResult<LibraryHydrationSnapshot>>,
    result_rx: async_channel::Receiver<ApplicationRuntimeResult<LibraryHydrationSnapshot>>,
    handle: Option<thread::JoinHandle<()>>,
}

impl LibraryHydrationWorker {
    pub(crate) fn new() -> Self {
        let (result_tx, result_rx) = async_channel::bounded(1);
        Self {
            result_tx,
            result_rx,
            handle: None,
        }
    }

    pub(crate) fn result_receiver(
        &self,
    ) -> async_channel::Receiver<ApplicationRuntimeResult<LibraryHydrationSnapshot>> {
        self.result_rx.clone()
    }

    /// Load the library, opening it under `library_root`.
    pub(crate) fn start(&mut self, store: Arc<dyn LibraryStore>, library_root: Option<PathBuf>) {
        debug_assert!(self.handle.is_none(), "library hydration is one-shot");
        let result_tx = self.result_tx.clone();
        self.handle = Some(thread::spawn(move || {
            let _ = result_tx.send_blocking(load_snapshot(store.as_ref(), library_root.as_deref()));
        }));
    }

    pub(crate) fn join_finished(&mut self) {
        if let Some(handle) = self.handle.take()
            && let Err(error) = handle.join()
        {
            eprintln!("sustain: library hydration worker panicked: {error:?}");
        }
    }

    pub(crate) fn shutdown(&mut self) {
        self.join_finished();
    }
}

pub(crate) fn load_snapshot(
    store: &dyn LibraryStore,
    library_root: Option<&Path>,
) -> ApplicationRuntimeResult<LibraryHydrationSnapshot> {
    let mut tracks = store
        .tracks()
        .map_err(|_| ApplicationRuntimeError::LibraryStoreFailed)?;
    let mut checked_library_root = store
        .checked_library_root()
        .map_err(|_| ApplicationRuntimeError::LibraryStoreFailed)?;
    let availability_check_started = std::time::Instant::now();
    let availability_at_open =
        settle_availability_at_open(store, &mut tracks, library_root, &mut checked_library_root);
    let availability_check_elapsed = availability_check_started.elapsed();
    let mut search_index = SearchIndex::new();
    search_index.rebuild(&tracks);
    let playlists = store
        .playlists()
        .map_err(|_| ApplicationRuntimeError::LibraryStoreFailed)?;
    let playlist_folders = store
        .playlist_folders()
        .map_err(|_| ApplicationRuntimeError::LibraryStoreFailed)?;
    let smart_playlists = store
        .smart_playlists()
        .map_err(|_| ApplicationRuntimeError::LibraryStoreFailed)?;
    let smart_shuffle_index = load_smart_shuffle_index(store)?;
    let track_playback_options = store
        .track_playback_options()
        .map_err(|_| ApplicationRuntimeError::LibraryStoreFailed)?;
    Ok(LibraryHydrationSnapshot {
        tracks,
        track_playback_options,
        search_index,
        playlists,
        playlist_folders,
        smart_playlists,
        smart_shuffle_index,
        checked_library_root,
        availability_at_open,
        availability_check_elapsed,
    })
}

pub(crate) fn load_smart_shuffle_index(
    store: &dyn LibraryStore,
) -> ApplicationRuntimeResult<Option<SmartShuffleIndex>> {
    let Some(stored) = store
        .load_smart_shuffle_index()
        .map_err(|_| ApplicationRuntimeError::LibraryStoreFailed)?
    else {
        return Ok(None);
    };
    if stored.schema_version != SMART_SHUFFLE_INDEX_SCHEMA_VERSION {
        // This is derived data. Failure to clear it is harmless: every load
        // keeps rejecting the stale schema until a successful rebuild replaces
        // the blob.
        let _ = store.clear_smart_shuffle_index();
        return Ok(None);
    }
    match SmartShuffleIndex::from_blob(&stored.index_blob) {
        // Acoustics another analyzer measured do not compare with current
        // ones; the rebuild replaces them with the current analyzer's.
        Ok(index)
            if index.acoustics_analyzer_version() == sustain_analysis::ANALYZER_VERSIONS.audio =>
        {
            Ok(Some(index))
        }
        _ => {
            // Same derived-data policy as the stale-schema path above.
            let _ = store.clear_smart_shuffle_index();
            Ok(None)
        }
    }
}

#[cfg(test)]
mod tests {
    use sustain_library_store::{LibraryStore, SqliteLibraryStore, StoredSmartShuffleIndex};

    use super::load_smart_shuffle_index;
    use crate::{SMART_SHUFFLE_INDEX_SCHEMA_VERSION, SmartShuffleIndex};

    fn store_index_measured_by(store: &SqliteLibraryStore, audio_analyzer_version: u32) {
        let index = SmartShuffleIndex::build(&[], &[], audio_analyzer_version, 0);
        store
            .save_smart_shuffle_index(&StoredSmartShuffleIndex {
                index_blob: index.to_blob().expect("serialise"),
                schema_version: SMART_SHUFFLE_INDEX_SCHEMA_VERSION,
            })
            .expect("save index");
    }

    #[test]
    fn an_index_of_the_current_analyzer_is_restored() {
        let store = SqliteLibraryStore::open_in_memory().expect("in-memory store");
        store_index_measured_by(&store, sustain_analysis::ANALYZER_VERSIONS.audio);

        assert!(matches!(load_smart_shuffle_index(&store), Ok(Some(_))));
    }

    #[test]
    fn an_index_of_acoustics_another_analyzer_measured_is_discarded() {
        let store = SqliteLibraryStore::open_in_memory().expect("in-memory store");
        store_index_measured_by(&store, sustain_analysis::ANALYZER_VERSIONS.audio - 1);

        assert!(matches!(load_smart_shuffle_index(&store), Ok(None)));
        assert_eq!(store.load_smart_shuffle_index(), Ok(None));
    }
}
