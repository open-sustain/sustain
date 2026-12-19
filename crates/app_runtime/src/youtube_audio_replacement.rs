// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! Replacing a track's audio with a YouTube download: who may, the
//! download, and what the user is told. The replacement itself is
//! published as every other is, by [`crate::audio_replacement`].

use std::time::Duration;

use sustain_domain::Track;
use sustain_i18n::gettext;

use crate::{
    ApplicationRuntime, ApplicationRuntimeError, ApplicationRuntimeResult, NotificationCategory,
    NotificationSeverity, YoutubeAudioDownloadResult,
    audio_replacement::AudioReplacementSource,
    metadata_writer::AudioReplacementResult,
    youtube_audio_downloader::{MAX_YOUTUBE_REPLACEMENT_DURATION, YoutubeAudioDownloadError},
};

pub const MAX_YOUTUBE_REPLACEMENT_SOURCE_BITRATE_KBPS: u32 = 192;
const MIN_YOUTUBE_REPLACEMENT_BITRATE_KBPS: u32 = 128;
const MAX_DURATION_DIFFERENCE: Duration = Duration::from_secs(2);

impl ApplicationRuntime {
    pub fn youtube_audio_replacement_is_eligible(&self, track_id: sustain_domain::TrackId) -> bool {
        self.library_track(track_id).is_some_and(track_is_eligible)
    }

    pub(super) fn request_youtube_audio_replacement(
        &mut self,
        track_id: sustain_domain::TrackId,
        url: String,
    ) -> ApplicationRuntimeResult<()> {
        self.ensure_no_conflicting_library_mutation()?;
        let track = self
            .library_track(track_id)
            .ok_or(ApplicationRuntimeError::TrackUnavailable)?;
        ensure_track_is_eligible(track)?;
        if !self
            .youtube_audio_downloader
            .as_ref()
            .ok_or(ApplicationRuntimeError::YoutubeAudioDownloadUnavailable)?
            .submit(track_id, url)
        {
            return Err(ApplicationRuntimeError::YoutubeAudioDownloadUnavailable);
        }
        self.register_pending_audio_replacement(track_id);
        let notification_id = self.push_persistent_notification(
            NotificationCategory::AudioReplacement,
            NotificationSeverity::Info,
            gettext("Downloading replacement audio from YouTube..."),
            false,
        );
        self.youtube_audio_replacement_notification_ids
            .insert(track_id, notification_id);
        Ok(())
    }

    pub fn set_youtube_audio_download_result_sink(
        &mut self,
        sink: async_channel::Sender<YoutubeAudioDownloadResult>,
    ) {
        self.youtube_audio_download_result_sink = Some(sink);
    }

    pub fn start_youtube_audio_downloader(&mut self) -> ApplicationRuntimeResult<()> {
        if self.youtube_audio_downloader.is_some() {
            return Ok(());
        }
        let sink = self
            .youtube_audio_download_result_sink
            .clone()
            .ok_or(ApplicationRuntimeError::YoutubeAudioDownloadUnavailable)?;
        self.youtube_audio_downloader = Some(
            crate::youtube_audio_downloader::YoutubeAudioDownloader::start(sink)
                .map_err(|_| ApplicationRuntimeError::YoutubeAudioDownloadUnavailable)?,
        );
        Ok(())
    }

    pub fn shutdown_youtube_audio_downloader(&mut self) {
        if let Some(downloader) = self.youtube_audio_downloader.take() {
            downloader.shutdown();
        }
    }

    pub fn apply_youtube_audio_download_result(&mut self, result: YoutubeAudioDownloadResult) {
        match result.outcome {
            Ok(staged) => {
                let submitted = self.metadata_writer().is_some_and(|writer| {
                    writer.replace_track_audio(
                        result.track_id,
                        staged,
                        AudioReplacementSource::Youtube,
                        self.settings.library.management_mode,
                    )
                });
                if !submitted {
                    self.finish_youtube_audio_replacement(
                        result.track_id,
                        NotificationSeverity::Error,
                        gettext("The downloaded audio could not be published safely."),
                    );
                }
            }
            Err(error) => {
                self.finish_youtube_audio_replacement(
                    result.track_id,
                    NotificationSeverity::Error,
                    youtube_audio_download_error_text(error),
                );
            }
        }
    }

    /// Tell the user how the YouTube replacement `result` ended.
    pub(crate) fn report_youtube_audio_replacement(&mut self, result: &AudioReplacementResult) {
        let (severity, body) = match &result.outcome {
            Ok(()) if result.original_retained => (
                NotificationSeverity::Warning,
                gettext(
                    "Replacement installed, but the previous audio file could not be moved to trash.",
                ),
            ),
            Ok(()) => (
                NotificationSeverity::Info,
                gettext("Track audio replaced from YouTube."),
            ),
            Err(error) => (
                NotificationSeverity::Error,
                crate::runtime_error_text(error),
            ),
        };
        self.finish_youtube_audio_replacement(result.track_id, severity, body);
    }

    fn finish_youtube_audio_replacement(
        &mut self,
        track_id: sustain_domain::TrackId,
        severity: NotificationSeverity,
        body: String,
    ) {
        if let Some(notification_id) = self
            .youtube_audio_replacement_notification_ids
            .remove(&track_id)
        {
            self.dismiss_notification(notification_id);
        }
        if !self.finish_pending_audio_replacement(track_id) {
            return;
        }
        self.push_ephemeral_notification(NotificationCategory::AudioReplacement, severity, body);
    }
}

fn youtube_audio_download_error_text(error: YoutubeAudioDownloadError) -> String {
    match error {
        YoutubeAudioDownloadError::InvalidUrl => gettext("Paste a valid YouTube URL."),
        YoutubeAudioDownloadError::YtDlpUnavailable => {
            gettext("Install yt-dlp and FFmpeg before replacing audio from YouTube.")
        }
        YoutubeAudioDownloadError::DownloadFailed => {
            gettext("yt-dlp could not download usable audio from that YouTube URL.")
        }
        YoutubeAudioDownloadError::OutputRejected => {
            gettext("yt-dlp returned an unsupported or unsafe audio file.")
        }
        YoutubeAudioDownloadError::PayloadTooLarge => {
            gettext("The downloaded YouTube replacement exceeded Sustain's size limit.")
        }
        YoutubeAudioDownloadError::TimedOut => {
            gettext("The YouTube audio download exceeded Sustain's time limit.")
        }
        YoutubeAudioDownloadError::Cancelled => {
            gettext("The YouTube audio download was cancelled.")
        }
    }
}

fn track_is_eligible(track: &Track) -> bool {
    !track.location.is_missing()
        && track
            .metadata
            .bitrate_kbps
            .is_some_and(|bitrate| bitrate <= MAX_YOUTUBE_REPLACEMENT_SOURCE_BITRATE_KBPS)
        && track
            .metadata
            .duration
            .is_some_and(|duration| duration <= MAX_YOUTUBE_REPLACEMENT_DURATION)
}

pub(crate) fn ensure_track_is_eligible(track: &Track) -> ApplicationRuntimeResult<()> {
    track_is_eligible(track)
        .then_some(())
        .ok_or(ApplicationRuntimeError::YoutubeAudioReplacementNotEligible)
}

pub(crate) fn validate_downloaded_audio(
    track: &Track,
    downloaded: &sustain_domain::TrackMetadata,
) -> ApplicationRuntimeResult<()> {
    let original_duration = track
        .metadata
        .duration
        .ok_or(ApplicationRuntimeError::YoutubeAudioReplacementNotEligible)?;
    let downloaded_duration = downloaded
        .duration
        .ok_or(ApplicationRuntimeError::AudioReplacementFailed)?;
    if downloaded_duration > MAX_YOUTUBE_REPLACEMENT_DURATION
        || original_duration.abs_diff(downloaded_duration) > MAX_DURATION_DIFFERENCE
    {
        return Err(ApplicationRuntimeError::AudioReplacementFailed);
    }
    let original_bitrate = track
        .metadata
        .bitrate_kbps
        .ok_or(ApplicationRuntimeError::YoutubeAudioReplacementNotEligible)?;
    let downloaded_bitrate = downloaded
        .bitrate_kbps
        .ok_or(ApplicationRuntimeError::AudioReplacementFailed)?;
    if downloaded_bitrate < MIN_YOUTUBE_REPLACEMENT_BITRATE_KBPS
        || downloaded_bitrate < original_bitrate
    {
        return Err(ApplicationRuntimeError::AudioReplacementFailed);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::time::SystemTime;

    use sustain_domain::{PlayStatistics, Rating, TrackLocation, TrackMetadata, TrackRelativePath};

    use super::*;

    #[test]
    fn eligibility_requires_present_track_at_or_below_threshold() {
        let mut track = sample_track();
        assert!(track_is_eligible(&track));

        track.metadata.bitrate_kbps = Some(MAX_YOUTUBE_REPLACEMENT_SOURCE_BITRATE_KBPS + 1);
        assert!(!track_is_eligible(&track));

        track.metadata.bitrate_kbps = None;
        assert!(!track_is_eligible(&track));

        track.metadata.bitrate_kbps = Some(96);
        track.metadata.duration = Some(MAX_YOUTUBE_REPLACEMENT_DURATION + Duration::from_secs(1));
        assert!(!track_is_eligible(&track));

        track.metadata.duration = Some(Duration::from_secs(180));
        track.location = TrackLocation::missing(relative_path("old.mp3"));
        assert!(!track_is_eligible(&track));
    }

    #[test]
    fn downloaded_audio_must_match_duration_and_not_reduce_quality() {
        let track = sample_track();
        let mut downloaded = TrackMetadata {
            duration: Some(Duration::from_secs(182)),
            bitrate_kbps: Some(128),
            ..TrackMetadata::default()
        };
        assert_eq!(validate_downloaded_audio(&track, &downloaded), Ok(()));

        downloaded.duration = Some(Duration::from_secs(183));
        assert_eq!(
            validate_downloaded_audio(&track, &downloaded),
            Err(ApplicationRuntimeError::AudioReplacementFailed)
        );

        downloaded.duration = Some(Duration::from_secs(180));
        downloaded.bitrate_kbps = Some(95);
        assert_eq!(
            validate_downloaded_audio(&track, &downloaded),
            Err(ApplicationRuntimeError::AudioReplacementFailed)
        );

        downloaded.duration = Some(MAX_YOUTUBE_REPLACEMENT_DURATION + Duration::from_secs(1));
        downloaded.bitrate_kbps = Some(128);
        assert_eq!(
            validate_downloaded_audio(&track, &downloaded),
            Err(ApplicationRuntimeError::AudioReplacementFailed)
        );
    }

    fn sample_track() -> Track {
        Track {
            id: sustain_domain::TrackId::new(1).expect("track id"),
            location: TrackLocation::available(relative_path("old.mp3")),
            metadata: TrackMetadata {
                duration: Some(Duration::from_secs(180)),
                bitrate_kbps: Some(96),
                ..TrackMetadata::default()
            },
            rating: Rating::unrated(),
            checked: true,
            statistics: PlayStatistics::default(),
            file_size_bytes: Some(1),
            has_embedded_artwork: Some(false),
            file_modified_at: Some(SystemTime::UNIX_EPOCH),
        }
    }

    fn relative_path(path: &str) -> TrackRelativePath {
        TrackRelativePath::new(path).expect("relative path")
    }
}
