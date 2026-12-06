// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! Playback of a whole list — a playlist, folder or album — as its Play
//! and Shuffle controls start it.

use sustain_app_runtime::{ApplicationCommand, PlaybackCommand, PlaybackQueueRequest};

use crate::{PlaybackChangedCallback, command_controller::SharedCommandController};

/// Play a whole list from its start, in order or shuffled (see
/// [`PlaybackCommand::PlayList`]).
pub(crate) fn play_list(
    command_controller: &SharedCommandController,
    queue: PlaybackQueueRequest,
    shuffle: bool,
    playback_changed: &PlaybackChangedCallback,
) {
    if command_controller.dispatch_succeeded(ApplicationCommand::Playback(
        PlaybackCommand::PlayList { queue, shuffle },
    )) {
        playback_changed();
    }
}
