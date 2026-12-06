// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! Reading, clearing and purging the listening history. Plays and skips
//! are logged with their count, in [`crate::playback`].

use sustain_domain::{ListeningEvent, ListeningHistoryScope};

use crate::{ApplicationRuntime, ApplicationRuntimeError, ApplicationRuntimeResult};

impl ApplicationRuntime {
    /// The listening history's entries in `scope`, in the order they were
    /// logged; none without a library.
    pub fn listening_history(
        &self,
        scope: ListeningHistoryScope,
    ) -> ApplicationRuntimeResult<Vec<ListeningEvent>> {
        let Some(store) = self.library_store.as_ref() else {
            return Ok(Vec::new());
        };
        store
            .listening_history(scope)
            .map_err(|_| ApplicationRuntimeError::LibraryStoreFailed)
    }

    pub(crate) fn clear_listening_history(&mut self) -> ApplicationRuntimeResult<()> {
        self.library_store
            .as_ref()
            .ok_or(ApplicationRuntimeError::LibraryServicesUnavailable)?
            .clear_listening_history()
            .map_err(|_| ApplicationRuntimeError::LibraryStoreFailed)
    }

    pub(crate) fn purge_listening_history(&mut self) -> ApplicationRuntimeResult<()> {
        self.library_store
            .as_ref()
            .ok_or(ApplicationRuntimeError::LibraryServicesUnavailable)?
            .purge_listening_history()
            .map_err(|_| ApplicationRuntimeError::LibraryStoreFailed)
    }
}
