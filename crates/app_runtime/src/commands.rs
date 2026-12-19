// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

use sustain_domain::{ApplicationCommand, LibraryManagementMode, PlaylistItem};

use crate::{ApplicationRuntime, ApplicationRuntimeError, ApplicationRuntimeResult};

/// What a command that took effect leaves its caller to know.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CommandOutcome {
    /// Nothing beyond the change itself.
    Done,
    /// The command made this playlist, folder or smart playlist.
    Created(PlaylistItem),
    /// The command replaced a track's audio before returning;
    /// `original_retained` says the original file could not go to the
    /// trash and is still in the library folder.
    AudioReplaced { original_retained: bool },
}

impl ApplicationRuntime {
    pub fn handle_command(
        &mut self,
        command: ApplicationCommand,
    ) -> ApplicationRuntimeResult<CommandOutcome> {
        let allowed_while_hydrating = match &command {
            ApplicationCommand::Playback(sustain_domain::PlaybackCommand::SetVolume(_)) => true,
            ApplicationCommand::UpdateSettings(settings) => {
                settings.library == self.settings.library
            }
            _ => false,
        };
        if self.library_hydration_state() != crate::LibraryHydrationState::Ready
            && !allowed_while_hydrating
        {
            self.ensure_library_hydrated()?;
        }
        match command {
            ApplicationCommand::Playback(command) => {
                self.handle_playback_command(command)?;
            }
            ApplicationCommand::UpdateSettings(settings) => {
                // Enforce the `audio ⇒ bpm ∧ key` invariant at the single
                // command chokepoint so the persisted file, the in-memory
                // state, and the background scheduler all agree: audio
                // analysis yields all three off one decode.
                let settings = {
                    let mut settings = settings;
                    settings.analysis = settings.analysis.normalized();
                    settings
                };
                if settings.library != self.settings.library {
                    self.ensure_library_hydrated()?;
                }
                if (self.library_task.is_occupied() || self.has_pending_track_file_work())
                    && settings.library != self.settings.library
                {
                    // The only narrow exception is the management-mode
                    // flip from managed → unmanaged DURING an active
                    // consolidation, same library path: the user is
                    // explicitly aborting the organization job they
                    // just started. Every other library change — and
                    // in particular any `library.path` change — is
                    // rejected outright while a background task or
                    // serialized retarget is still moving files.
                    let cancellation_allowed = self
                        .library_task
                        .status()
                        .is_library_consolidation_running()
                        && self.settings.library.path == settings.library.path
                        && self.settings.library.management_mode
                            == LibraryManagementMode::CopyAddedFilesIntoLibrary
                        && settings.library.management_mode
                            == LibraryManagementMode::ReferenceFilesInPlace;

                    if cancellation_allowed {
                        self.library_task.request_cancellation_of(
                            crate::library_task::LibraryTaskKind::Organize,
                        );
                    } else {
                        return Err(ApplicationRuntimeError::BackgroundTaskRunning);
                    }
                }
                // A new library root must be a folder: tracks are checked
                // against it at once, so a mistyped or unmounted one would
                // mark them all missing. Clearing the root, or keeping one
                // that has since gone away, is not a change to check.
                if settings.library.path != self.settings.library.path
                    && let Some(library_path) = settings.library.path.as_deref()
                {
                    crate::library_root_check::ensure_library_root_is_a_folder(library_path)?;
                }
                let organized_library_contract_changed = settings.library.management_mode
                    == LibraryManagementMode::CopyAddedFilesIntoLibrary
                    && (self.settings.library.management_mode
                        != LibraryManagementMode::CopyAddedFilesIntoLibrary
                        || settings.library.path != self.settings.library.path);
                if organized_library_contract_changed {
                    let library_path = crate::resolve_library_root(settings.library_path())
                        .ok_or(ApplicationRuntimeError::LibraryPathUnavailable)?;
                    self.ensure_managed_library_filesystem_supported_at(&library_path)?;
                }
                let previous_library_path = self.settings.library.path.clone();
                let previous_analysis = self.settings.analysis;
                let previous_online = self.settings.online;
                let previous_resource_usage = self.settings.background_jobs.resource_usage;
                let previous_analyze_on_battery = self.settings.background_jobs.analyze_on_battery;
                if settings.library.path != previous_library_path {
                    self.forget_checked_library_root()?;
                }
                if let Some(settings_store) = &self.settings_store {
                    settings_store
                        .save_settings(settings.clone())
                        .map_err(|_| ApplicationRuntimeError::SettingsSaveFailed)?;
                }
                self.settings = settings;
                if self.settings.library.path != previous_library_path {
                    self.library_root = crate::resolve_library_root(self.settings.library_path());
                }
                // Before the workers learn the root: told it, an idle sweep
                // polls the store, which must already hold the availability
                // under it.
                if self.settings.library.path != previous_library_path {
                    self.check_track_availability_under_chosen_root();
                }
                // Propagate analysis-tickbox changes to the background
                // scheduler so toggling a capability off stops the
                // worker between tracks (matching the managed-library
                // cancellation precedent). Library-path changes also
                // propagate so the worker resolves paths against the
                // new root.
                if self.settings.analysis != previous_analysis
                    && let Some(scheduler) = self.analysis_scheduler()
                {
                    scheduler.update_settings(self.settings.analysis);
                }
                if self.settings.library.path != previous_library_path
                    && let Some(scheduler) = self.analysis_scheduler()
                {
                    scheduler.set_library_path(self.library_root.clone());
                }
                if self.settings.online != previous_online
                    && let Some(scheduler) = self.online_scheduler()
                {
                    scheduler.update_settings(self.settings.online);
                }
                if self.settings.library.path != previous_library_path
                    && let Some(scheduler) = self.online_scheduler()
                {
                    scheduler.set_library_path(self.library_root.clone());
                }
                if self.settings.library.path != previous_library_path
                    && let Some(writer) = self.metadata_writer()
                {
                    writer.set_library_path(self.library_root.clone());
                }
                // Resource-usage flips trigger a teardown + respawn of
                // the analysis worker pool at the new size + priority.
                if self.settings.background_jobs.resource_usage != previous_resource_usage
                    && let Some(scheduler) = self.analysis_scheduler()
                {
                    scheduler.update_resource_usage(self.settings.background_jobs.resource_usage);
                }
                if self.settings.background_jobs.analyze_on_battery != previous_analyze_on_battery {
                    self.update_analysis_battery_hold();
                }
            }
            ApplicationCommand::ScanLibrary { library_path } => {
                self.scan_library(library_path)?;
            }
            ApplicationCommand::RemoveTracksFromLibrary { track_ids } => {
                self.remove_tracks_from_library(&track_ids)?;
            }
            ApplicationCommand::MoveTrackToTrash { track_id } => {
                self.move_track_to_trash(track_id)?;
            }
            ApplicationCommand::RelocateMissingTrack {
                track_id,
                replacement_path,
            } => {
                self.relocate_missing_track(track_id, &replacement_path)?;
            }
            ApplicationCommand::RelocateMissingTracks { relocations } => {
                self.relocate_missing_tracks(relocations)?;
            }
            ApplicationCommand::ReplaceTrackAudioFromYoutube { track_id, url } => {
                self.request_youtube_audio_replacement(track_id, url)?;
            }
            ApplicationCommand::ReplaceTrackAudio { track_id, audio } => {
                return self.replace_track_audio_from_file(track_id, &audio);
            }
            ApplicationCommand::ConsolidateDuplicateTracks(request) => {
                self.consolidate_duplicate_tracks(request)?;
            }
            ApplicationCommand::ConsolidateVerifiedDuplicates(merges) => {
                self.consolidate_verified_duplicates(merges)?;
            }
            ApplicationCommand::SetTracksChecked { track_ids, checked } => {
                self.set_tracks_checked(&track_ids, checked)?
            }
            ApplicationCommand::SetRating { track_id, rating } => {
                self.set_rating(track_id, rating)?;
            }
            ApplicationCommand::CreatePlaylist {
                name,
                parent_folder_id,
            } => {
                let playlist_id = self.create_playlist(name, parent_folder_id, Vec::new())?;
                return Ok(CommandOutcome::Created(PlaylistItem::Playlist(playlist_id)));
            }
            ApplicationCommand::RenamePlaylist { playlist_id, name } => {
                self.rename_playlist(playlist_id, name)?;
            }
            ApplicationCommand::DeletePlaylist { playlist_id } => {
                self.delete_playlist(playlist_id)?;
            }
            ApplicationCommand::AddTracksToPlaylist {
                playlist_id,
                track_ids,
            } => {
                self.add_tracks_to_playlist(playlist_id, track_ids)?;
            }
            ApplicationCommand::RemoveTracksFromPlaylist {
                playlist_id,
                track_ids,
            } => {
                self.remove_tracks_from_playlist(playlist_id, track_ids)?;
            }
            ApplicationCommand::MovePlaylistEntries {
                playlist_id,
                track_ids,
                new_position,
            } => {
                self.move_playlist_entries(playlist_id, track_ids, new_position)?;
            }
            ApplicationCommand::CreatePlaylistFolder {
                name,
                parent_folder_id,
            } => {
                let folder_id = self.create_playlist_folder(name, parent_folder_id)?;
                return Ok(CommandOutcome::Created(PlaylistItem::Folder(folder_id)));
            }
            ApplicationCommand::RenamePlaylistFolder { folder_id, name } => {
                self.rename_playlist_folder(folder_id, name)?;
            }
            ApplicationCommand::DeletePlaylistFolder { folder_id } => {
                self.delete_playlist_folder(folder_id)?;
            }
            ApplicationCommand::CreateSmartPlaylist {
                name,
                parent_folder_id,
                rules,
            } => {
                let smart_playlist_id =
                    self.create_smart_playlist(name, parent_folder_id, rules)?;
                return Ok(CommandOutcome::Created(PlaylistItem::SmartPlaylist(
                    smart_playlist_id,
                )));
            }
            ApplicationCommand::UpdateSmartPlaylist {
                smart_playlist_id,
                name,
                rules,
            } => {
                self.update_smart_playlist(smart_playlist_id, name, rules)?;
            }
            ApplicationCommand::DeleteSmartPlaylist { smart_playlist_id } => {
                self.delete_smart_playlist(smart_playlist_id)?;
            }
            ApplicationCommand::SetPlaylistItemPicture { item, picture } => {
                self.set_playlist_item_picture(item, picture)?;
            }
            ApplicationCommand::MovePlaylistItem {
                item,
                target_parent_folder_id,
                position,
            } => {
                self.move_playlist_item(item, target_parent_folder_id, position)?;
            }
            ApplicationCommand::UpdateMetadata { track_id, change } => {
                self.update_metadata(track_id, *change)?;
            }
            ApplicationCommand::ResetPlayCount { track_id } => {
                self.reset_play_count(track_id)?;
            }
            ApplicationCommand::SetPlayStatistics {
                track_id,
                play_count,
                skip_count,
                last_played_at,
                last_skipped_at,
            } => {
                self.set_play_statistics(
                    track_id,
                    play_count,
                    skip_count,
                    last_played_at,
                    last_skipped_at,
                )?;
            }
            ApplicationCommand::SetDateAdded {
                track_ids,
                date_added,
            } => {
                self.set_date_added(&track_ids, date_added)?;
            }
            ApplicationCommand::ChangeTrackPlaybackOptions { track_ids, change } => {
                self.change_track_playback_options(&track_ids, &change)?;
            }
            ApplicationCommand::ClearListeningHistory => self.clear_listening_history()?,
            ApplicationCommand::PurgeListeningHistory => self.purge_listening_history()?,
            ApplicationCommand::SetArtwork { track_id, artwork } => {
                self.set_artwork(track_id, artwork)?;
            }
            ApplicationCommand::SetFetchedArtwork {
                track_id,
                artwork,
                fetched_at,
            } => {
                self.set_fetched_artwork(track_id, artwork, fetched_at)?;
            }
            ApplicationCommand::FetchArtwork { track_id } => {
                self.fetch_artwork(track_id)?;
            }
            ApplicationCommand::AddExternalLibraryItems { paths } => {
                self.add_external_library_items(paths)?;
            }
            ApplicationCommand::SetDeviceLayout { device_id, layout } => {
                self.set_device_layout(device_id, layout)?;
            }
            ApplicationCommand::SetDeviceSubPath {
                device_id,
                sub_path,
            } => {
                self.set_device_sub_path(device_id, sub_path)?;
            }
            ApplicationCommand::SetDeviceFilesPerFolderCap { device_id, cap } => {
                self.set_device_files_per_folder_cap(device_id, cap)?;
            }
            ApplicationCommand::SetDeviceSyncEntireLibrary { device_id, enabled } => {
                self.set_device_sync_entire_library(device_id, enabled)?;
            }
            ApplicationCommand::SetDeviceSelection {
                device_id,
                selection,
            } => {
                self.set_device_selection(device_id, selection)?;
            }
            ApplicationCommand::SetDeviceArtistSelection { device_id, artists } => {
                self.set_device_artist_selection(device_id, artists)?;
            }
            ApplicationCommand::RenameDevice { device_id, label } => {
                self.rename_device(device_id, label)?;
            }
            ApplicationCommand::ForgetDevice { device_id } => {
                self.forget_device(device_id)?;
            }
            ApplicationCommand::SyncDevice {
                device_id,
                remove_stale,
            } => {
                self.start_device_sync(device_id, remove_stale)?;
            }
            ApplicationCommand::AnalyzeDeviceTracks { device_id } => {
                self.analyze_device_tracks(device_id)?;
            }
        }

        Ok(CommandOutcome::Done)
    }
}
