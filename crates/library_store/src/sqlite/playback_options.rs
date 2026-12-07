// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! How each track plays: a row per track whose options are not the
//! defaults.

use std::time::Duration;

use sustain_domain::{PlaybackRange, TrackPlaybackOptions, VolumeAdjustment};

use super::*;
use crate::sqlite_rows::track_id_from_db;

pub(super) fn track_playback_options(
    connection: &Connection,
) -> StoreResult<HashMap<TrackId, TrackPlaybackOptions>> {
    let mut statement = connection
        .prepare(
            "SELECT track_id, volume_adjustment_percent, start_ms, stop_ms, skip_when_shuffling
             FROM track_playback_options",
        )
        .map_err(StoreError::from)?;
    let rows = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, Option<i64>>(2)?,
                row.get::<_, Option<i64>>(3)?,
                row.get::<_, bool>(4)?,
            ))
        })
        .map_err(StoreError::from)?;
    rows.map(|row| {
        let (track_id, volume_adjustment, start, stop, skip_when_shuffling) =
            row.map_err(StoreError::from)?;
        let options = TrackPlaybackOptions {
            volume_adjustment: VolumeAdjustment::new(volume_adjustment)
                .ok_or_else(|| invalid("volume adjustment"))?,
            range: PlaybackRange::new(
                start.map(milliseconds).transpose()?,
                stop.map(milliseconds).transpose()?,
            )
            .ok_or_else(|| invalid("start and stop times"))?,
            skip_when_shuffling,
        };
        Ok((track_id_from_db(track_id)?, options))
    })
    .collect()
}

/// Give each track its options, all of them or none. A track given the
/// default options keeps no row.
pub(super) fn save_track_playback_options(
    connection: &mut Connection,
    options: &[(TrackId, TrackPlaybackOptions)],
) -> StoreResult<()> {
    let transaction = connection.transaction().map_err(StoreError::from)?;
    {
        let mut delete = transaction
            .prepare_cached("DELETE FROM track_playback_options WHERE track_id = ?1")
            .map_err(StoreError::from)?;
        let mut upsert = transaction
            .prepare_cached(
                "INSERT INTO track_playback_options
                     (track_id, volume_adjustment_percent, start_ms, stop_ms, skip_when_shuffling)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT (track_id) DO UPDATE SET
                     volume_adjustment_percent = excluded.volume_adjustment_percent,
                     start_ms = excluded.start_ms,
                     stop_ms = excluded.stop_ms,
                     skip_when_shuffling = excluded.skip_when_shuffling",
            )
            .map_err(StoreError::from)?;
        for (track_id, track_options) in options {
            if *track_options == TrackPlaybackOptions::default() {
                delete.execute(params![track_id.get()])
            } else {
                upsert.execute(params![
                    track_id.get(),
                    track_options.volume_adjustment.percent(),
                    track_options.range.start().map(as_milliseconds),
                    track_options.range.stop().map(as_milliseconds),
                    track_options.skip_when_shuffling,
                ])
            }
            .map_err(StoreError::from)?;
        }
    }
    transaction.commit().map_err(StoreError::from)
}

fn as_milliseconds(time: Duration) -> i64 {
    i64::try_from(time.as_millis()).unwrap_or(i64::MAX)
}

fn milliseconds(stored: i64) -> StoreResult<Duration> {
    u64::try_from(stored)
        .map(Duration::from_millis)
        .map_err(|_| invalid("time"))
}

fn invalid(what: &str) -> StoreError {
    StoreError::InvalidStoredEnum(format!("track playback options: {what}"))
}
