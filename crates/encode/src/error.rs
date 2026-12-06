// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! The error surface of an encode.
//!
//! Kept small: callers map these into their own notifications, so finer
//! GStreamer detail belongs in the message string, not in extra variants
//! the caller would have to branch on.

use std::fmt;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum EncodeError {
    /// A required GStreamer element (named) is not installed. Surfaced
    /// before an encode starts so the user gets a precise message.
    MissingGstElement(String),
    /// GStreamer could not initialize at all.
    GstInitFailed,
    /// The pipeline could not be constructed or linked.
    PipelineBuildFailed,
    /// The pipeline reported an error (message attached).
    EncodeFailed(String),
    /// The caller requested cancellation.
    Cancelled,
}

impl fmt::Display for EncodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingGstElement(name) => {
                write!(f, "required GStreamer element `{name}` is not installed")
            }
            Self::GstInitFailed => f.write_str("GStreamer could not be initialized"),
            Self::PipelineBuildFailed => f.write_str("the encoding pipeline could not be built"),
            Self::EncodeFailed(detail) => write!(f, "encoding failed: {detail}"),
            Self::Cancelled => f.write_str("encoding was cancelled"),
        }
    }
}

impl std::error::Error for EncodeError {}

pub type EncodeResult<T> = Result<T, EncodeError>;
