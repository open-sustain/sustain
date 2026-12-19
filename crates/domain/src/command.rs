// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

use std::path::PathBuf;
use std::time::SystemTime;

use crate::{
    DeviceLayout, DuplicateConsolidationRequest, FilesPerFolderCap, MetadataChange,
    PlaybackCommand, PlaylistFolderId, PlaylistId, PlaylistItem, Rating, SmartPlaylistId,
    SmartPlaylistRuleSet, SyncDeviceId, TrackId, TrackPlaybackOptionsChange, UserSettings,
    VerifiedDuplicateMerge,
};

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ApplicationCommand {
    Playback(PlaybackCommand),
    SetTracksChecked {
        track_ids: Vec<TrackId>,
        checked: bool,
    },
    SetRating {
        track_id: TrackId,
        rating: Rating,
    },
    CreatePlaylist {
        name: String,
        parent_folder_id: Option<PlaylistFolderId>,
    },
    RenamePlaylist {
        playlist_id: PlaylistId,
        name: String,
    },
    DeletePlaylist {
        playlist_id: PlaylistId,
    },
    AddTracksToPlaylist {
        playlist_id: PlaylistId,
        track_ids: Vec<TrackId>,
    },
    RemoveTracksFromPlaylist {
        playlist_id: PlaylistId,
        track_ids: Vec<TrackId>,
    },
    /// Reorder one or more tracks within an existing playlist.
    ///
    /// The moved tracks are extracted from the playlist (preserving the
    /// authoritative entry order among themselves), then re-inserted as a
    /// single contiguous block at `new_position`. `new_position` is the
    /// insertion index in the *post-removal* entries list and is clamped to
    /// the list's length, so the saturating `u32::MAX` value lands the
    /// block at the tail.
    MovePlaylistEntries {
        playlist_id: PlaylistId,
        track_ids: Vec<TrackId>,
        new_position: u32,
    },
    CreatePlaylistFolder {
        name: String,
        parent_folder_id: Option<PlaylistFolderId>,
    },
    RenamePlaylistFolder {
        folder_id: PlaylistFolderId,
        name: String,
    },
    DeletePlaylistFolder {
        folder_id: PlaylistFolderId,
    },
    CreateSmartPlaylist {
        name: String,
        parent_folder_id: Option<PlaylistFolderId>,
        rules: SmartPlaylistRuleSet,
    },
    UpdateSmartPlaylist {
        smart_playlist_id: SmartPlaylistId,
        name: String,
        rules: SmartPlaylistRuleSet,
    },
    DeleteSmartPlaylist {
        smart_playlist_id: SmartPlaylistId,
    },
    /// Show `picture`, an encoded image, in the item's header in place of
    /// the artwork of its albums; `None` returns to the album artwork.
    SetPlaylistItemPicture {
        item: PlaylistItem,
        picture: Option<Vec<u8>>,
    },
    MovePlaylistItem {
        item: PlaylistItem,
        target_parent_folder_id: Option<PlaylistFolderId>,
        /// The slot among the target folder's children as they stand before
        /// the move, counting the item itself when it is already one of them:
        /// `0` is before the first child, `n` after the n-th.
        position: u32,
    },
    UpdateMetadata {
        track_id: TrackId,
        change: Box<MetadataChange>,
    },
    ResetPlayCount {
        track_id: TrackId,
    },
    /// Take these as the track's play and skip counts and the dates of
    /// its last play and skip, in place of the ones it has, as a library
    /// carried over from another player holds them. The listening
    /// history is left as it is: it records plays, and none was made.
    SetPlayStatistics {
        track_id: TrackId,
        play_count: u64,
        skip_count: u64,
        last_played_at: Option<SystemTime>,
        last_skipped_at: Option<SystemTime>,
    },
    /// Take `date_added` as when `track_ids` were added to the library,
    /// in place of the date each has. All of them change or none does.
    SetDateAdded {
        track_ids: Vec<TrackId>,
        date_added: SystemTime,
    },
    /// Change how `track_ids` play: their volume adjustment, the part of
    /// them that plays, whether a shuffle passes over them. All of them
    /// change or none does.
    ChangeTrackPlaybackOptions {
        track_ids: Vec<TrackId>,
        change: TrackPlaybackOptionsChange,
    },
    /// Hide every entry of the listening history from the History view;
    /// the year retrospectives still count them.
    ClearListeningHistory,
    /// Delete the whole listening history, and with it every year's
    /// retrospective.
    PurgeListeningHistory,
    SetArtwork {
        track_id: TrackId,
        artwork: Option<Vec<u8>>,
    },
    /// Apply a remotely fetched cover, `artwork`, to `track_id` only if
    /// the track's artwork is still at `fetched_at`, the revision its fetch
    /// started from: a cover chosen or cleared since wins (#372).
    SetFetchedArtwork {
        track_id: TrackId,
        artwork: Vec<u8>,
        fetched_at: ArtworkRevision,
    },
    /// Trigger an explicit remote artwork lookup for `track_id`.
    /// The runtime enqueues the work on the background fetcher and
    /// returns immediately; the outcome is delivered later through
    /// the runtime's artwork-fetch result sink.
    FetchArtwork {
        track_id: TrackId,
    },
    /// Remove tracks from the library, all or none. Their files stay on
    /// disk.
    RemoveTracksFromLibrary {
        track_ids: Vec<TrackId>,
    },
    MoveTrackToTrash {
        track_id: TrackId,
    },
    /// Attach an existing missing library row to a replacement audio file.
    /// The runtime preserves the row id and all authoritative library data;
    /// only the source location and disposable file-derived observations
    /// change.
    RelocateMissingTrack {
        track_id: TrackId,
        replacement_path: PathBuf,
    },
    /// Attach each missing library row to the file found for it, as
    /// [`Self::RelocateMissingTrack`] does for one. A relocation that
    /// fails is reported; the others go on.
    RelocateMissingTracks {
        relocations: Vec<(TrackId, PathBuf)>,
    },
    /// Download the best available audio for one YouTube video through the
    /// user's installed `yt-dlp`, validate it, and replace this row's source
    /// file without changing its library identity.
    ReplaceTrackAudioFromYoutube {
        track_id: TrackId,
        url: String,
    },
    /// Replace this row's audio with a copy of the file at `audio`, without
    /// changing its library identity: its library fields, rating, play
    /// statistics and playlists stay, its analysis starts over, and the
    /// original file goes to the trash.
    ReplaceTrackAudio {
        track_id: TrackId,
        audio: PathBuf,
    },
    ConsolidateDuplicateTracks(DuplicateConsolidationRequest),
    /// Merge each previewed group the audio verified as one recording, one
    /// group at a time, cancellable between merges. A group whose tracks
    /// changed since the preview, or whose audio no longer verifies, is
    /// skipped and reported.
    ConsolidateVerifiedDuplicates(Vec<VerifiedDuplicateMerge>),
    AddExternalLibraryItems {
        paths: Vec<PathBuf>,
    },
    UpdateSettings(UserSettings),
    ScanLibrary {
        library_path: PathBuf,
    },

    // --- Device sync (issues #23 / #24) ---
    /// Set the on-drive layout written for a device. Creates the
    /// device's saved-config row if it does not exist yet.
    SetDeviceLayout {
        device_id: SyncDeviceId,
        layout: DeviceLayout,
    },
    /// Set the sub-path under the device root to sync into (empty = root).
    SetDeviceSubPath {
        device_id: SyncDeviceId,
        sub_path: crate::DeviceRelativePath,
    },
    /// Set the per-folder file cap for the folder-per-playlist layout.
    SetDeviceFilesPerFolderCap {
        device_id: SyncDeviceId,
        cap: FilesPerFolderCap,
    },
    /// Choose whether every library track goes to a device, on top of
    /// its ticked playlists and artists.
    SetDeviceSyncEntireLibrary {
        device_id: SyncDeviceId,
        enabled: bool,
    },
    /// Replace the ticked playlists/smart-playlists for a device.
    SetDeviceSelection {
        device_id: SyncDeviceId,
        selection: Vec<PlaylistItem>,
    },
    /// Replace the ticked artists for a device.
    SetDeviceArtistSelection {
        device_id: SyncDeviceId,
        artists: Vec<String>,
    },
    /// Rename the device as shown in the sidebar.
    RenameDevice {
        device_id: SyncDeviceId,
        label: String,
    },
    /// Forget a device: drop its saved selection, options, and manifest.
    /// Does not touch the device's contents.
    ForgetDevice {
        device_id: SyncDeviceId,
    },
    /// Start an incremental sync of the device's ticked playlists/artists. When
    /// `remove_stale` is false, tracks no longer in the selection are
    /// left on the device; when true, they are deleted (the UI confirms
    /// destructive removals before setting this).
    SyncDevice {
        device_id: SyncDeviceId,
        remove_stale: bool,
    },
    /// Run analysis (BPM / key / waveform) over the tracks in a device's
    /// ticked playlists/artists that are still missing it — the Pioneer
    /// export's "analyse the missing ones" action.
    AnalyzeDeviceTracks {
        device_id: SyncDeviceId,
    },
}

/// How many times a track's artwork was set this session: a fetch that
/// started from one revision applies only while it is still current.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ArtworkRevision(u64);

impl ArtworkRevision {
    /// The revision after this one.
    #[must_use]
    pub fn next(self) -> Self {
        Self(self.0 + 1)
    }
}
