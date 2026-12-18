// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! `sustain agent artwork`: embed a cover in tracks, or remove theirs.

use std::collections::BTreeSet;

use serde_json::json;
use sustain_app_runtime::{ApplicationCommand, ApplicationRuntime, TrackId};
use sustain_artwork::ArtworkDimensions;

use crate::report::{InputProblem, Ran, Report, error_name};

/// An image checked to be one Sustain embeds.
#[derive(Debug)]
pub(crate) struct Image {
    pub(crate) bytes: Vec<u8>,
    pub(crate) dimensions: ArtworkDimensions,
}

#[derive(Debug)]
pub(crate) struct ArtworkRequest {
    pub(crate) track_ids: Vec<TrackId>,
    /// `None` removes the tracks' covers.
    pub(crate) image: Option<Image>,
}

pub(crate) fn run(
    request: ArtworkRequest,
    runtime: &mut ApplicationRuntime,
    dry_run: bool,
) -> Result<Ran, Report> {
    let mut problems = Vec::new();
    let mut available = Vec::new();
    let mut file_missing = Vec::new();
    for &track_id in &request.track_ids {
        match runtime.library_track(track_id) {
            None => problems.push(InputProblem {
                line: None,
                message: format!("no track has id {}", track_id.get()),
            }),
            Some(track) if track.location.is_missing() => file_missing.push(track_id.get()),
            Some(_) => available.push(track_id),
        }
    }
    if !problems.is_empty() {
        return Err(Report::invalid_input(&problems));
    }

    let artwork = request.image.as_ref().map(|image| {
        json!({
            "width": image.dimensions.width,
            "height": image.dimensions.height,
            "bytes": image.bytes.len(),
        })
    });
    let refused = file_missing
        .iter()
        .map(|id| json!({ "id": id, "reason": "file_missing" }))
        .collect::<Vec<_>>();
    if dry_run {
        let output = json!({
            "dry_run": true,
            "artwork": artwork,
            "to_change": available.iter().map(|id| id.get()).collect::<Vec<_>>(),
            "refused": refused,
        });
        return Ok(Ran::new(output, !file_missing.is_empty(), BTreeSet::new()));
    }

    let mut changed = BTreeSet::new();
    let mut failed = Vec::new();
    for track_id in available {
        let command = ApplicationCommand::SetArtwork {
            track_id,
            artwork: request.image.as_ref().map(|image| image.bytes.clone()),
        };
        match runtime.handle_command(command) {
            Ok(_) => {
                changed.insert(track_id);
            }
            Err(error) => failed.push(json!({ "id": track_id.get(), "error": error_name(&error) })),
        }
    }
    let incomplete = !refused.is_empty() || !failed.is_empty();
    let output = json!({
        "dry_run": false,
        "artwork": artwork,
        "changed": changed.iter().map(|id| id.get()).collect::<Vec<_>>(),
        "refused": refused,
        "failed": failed,
    });
    Ok(Ran::new(output, incomplete, changed))
}
