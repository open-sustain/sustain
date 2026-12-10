// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! The GStreamer half shared by every encode: making the elements of the
//! encoding chain and running a pipeline to its end.

use std::path::Path;
use std::time::Duration;

use gst::prelude::*;
use gstreamer as gst;
use sustain_domain::EncodingProfile;

use crate::{
    CONVERT_FACTORY, EncodeError, EncodeProgress, EncodeResult, EncoderProperty, RESAMPLE_FACTORY,
    SINK_FACTORY, encoder_element, first_missing_element, required_elements,
};

/// How often the run loop wakes to pump the bus, sample progress, and
/// check for cancellation.
const POLL_INTERVAL: Duration = Duration::from_millis(100);

/// Initialize GStreamer and check that every element a pipeline fed by
/// `source` needs to encode under `profile` is installed.
pub fn ensure_available(source: &[&'static str], profile: EncodingProfile) -> EncodeResult<()> {
    gst::init().map_err(|_| EncodeError::GstInitFailed)?;
    match first_missing_element(&required_elements(source, profile), |name| {
        gst::ElementFactory::find(name).is_some()
    }) {
        Some(missing) => Err(EncodeError::MissingGstElement(missing.to_owned())),
        None => Ok(()),
    }
}

/// A new element of `factory`.
pub fn make(factory: &str) -> EncodeResult<gst::Element> {
    gst::ElementFactory::make(factory)
        .build()
        .map_err(|_| EncodeError::MissingGstElement(factory.to_owned()))
}

/// The chain after the source, in order — convert, resample, the
/// profile's encoder, and a sink writing `destination` — added to
/// `pipeline` and linked, the encoder fed the profile's sample format
/// where it fixes one. Returns the chain's first element, for the source
/// to link to.
pub fn add_encoding_chain(
    pipeline: &gst::Pipeline,
    profile: EncodingProfile,
    destination: &Path,
) -> EncodeResult<gst::Element> {
    let convert = make(CONVERT_FACTORY)?;
    let resample = make(RESAMPLE_FACTORY)?;
    let element = encoder_element(profile);
    let encoder = make(element.factory)?;
    apply_properties(&encoder, &element.properties);
    let sink = make(SINK_FACTORY)?;
    sink.set_property("location", path_to_gst_string(destination)?);

    pipeline
        .add_many([&convert, &resample, &encoder, &sink])
        .map_err(|_| EncodeError::PipelineBuildFailed)?;
    let encoder_input = match element.sample_format {
        Some(format) => gst::Caps::builder("audio/x-raw")
            .field("format", format)
            .build(),
        None => gst::Caps::new_any(),
    };
    convert
        .link(&resample)
        .and_then(|()| resample.link_filtered(&encoder, &encoder_input))
        .and_then(|()| encoder.link(&sink))
        .map_err(|_| EncodeError::PipelineBuildFailed)?;
    Ok(convert)
}

/// Play `pipeline` until its end, reporting monotonic progress and polling
/// `cancelled`, then tear it down whatever the outcome, so the files and
/// devices it holds are released before the caller goes on.
pub fn run_to_end(
    pipeline: &gst::Pipeline,
    progress: &mut dyn FnMut(EncodeProgress),
    cancelled: &dyn Fn() -> bool,
) -> EncodeResult<()> {
    let outcome = run(pipeline, progress, cancelled);
    let _ = pipeline.set_state(gst::State::Null);
    outcome
}

fn run(
    pipeline: &gst::Pipeline,
    progress: &mut dyn FnMut(EncodeProgress),
    cancelled: &dyn Fn() -> bool,
) -> EncodeResult<()> {
    let bus = pipeline.bus().ok_or(EncodeError::PipelineBuildFailed)?;
    pipeline
        .set_state(gst::State::Playing)
        .map_err(|_| EncodeError::PipelineBuildFailed)?;

    let mut highest_percent = 0u8;
    loop {
        if cancelled() {
            return Err(EncodeError::Cancelled);
        }

        if let Some(message) = bus.timed_pop(gst::ClockTime::from_mseconds(
            POLL_INTERVAL.as_millis() as u64,
        )) {
            match message.view() {
                gst::MessageView::Eos(_) => return Ok(()),
                gst::MessageView::Error(error) => {
                    return Err(EncodeError::EncodeFailed(error.error().to_string()));
                }
                _ => {}
            }
        }

        if let Some(percent) = sample_progress(pipeline)
            && percent > highest_percent
        {
            highest_percent = percent;
            progress(EncodeProgress {
                percent: highest_percent,
            });
        }
    }
}

fn sample_progress(pipeline: &gst::Pipeline) -> Option<u8> {
    let position = pipeline.query_position::<gst::ClockTime>()?;
    let duration = pipeline.query_duration::<gst::ClockTime>()?;
    let duration_ns = duration.nseconds();
    if duration_ns == 0 {
        return None;
    }
    let ratio = u128::from(position.nseconds().min(duration_ns)) * 100 / u128::from(duration_ns);
    Some(ratio.min(100) as u8)
}

fn apply_properties(element: &gst::Element, properties: &[EncoderProperty]) {
    for property in properties {
        match *property {
            EncoderProperty::Bool(name, value) => element.set_property(name, value),
            EncoderProperty::Int(name, value) => element.set_property(name, value),
            EncoderProperty::EnumNick(name, nick) => {
                element.set_property_from_str(name, nick);
            }
        }
    }
}

/// `path` as the string GStreamer's location properties take.
pub fn path_to_gst_string(path: &Path) -> EncodeResult<String> {
    path.to_str()
        .map(ToOwned::to_owned)
        .ok_or(EncodeError::PipelineBuildFailed)
}
