// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! Create Version: converting the selected tracks into the encoding format
//! on a worker thread, its progress and outcome applied back on the GTK
//! loop. The runtime reports both through the notification lane.

use std::rc::Rc;
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::Duration;

use gtk::glib;
use sustain_app_runtime::{
    ApplicationRuntimeError, TrackConversionProgress, TrackConversionResult,
    run_track_conversion_task,
};
use sustain_i18n::{gettext, tr_format};

use crate::SharedRuntime;
use crate::track_context::{TrackActionInvocation, TrackContextAction};

enum WorkerEvent {
    Progress(TrackConversionProgress),
    Finished(Result<TrackConversionResult, ApplicationRuntimeError>),
}

/// The Create Version item, shown when a selected track can be converted
/// and worded for the format it would be converted into.
pub(super) fn create_version_action(runtime: &SharedRuntime) -> TrackContextAction {
    let label = {
        let runtime = runtime.clone();
        Rc::new(move || {
            tr_format!(
                // Translators: {format} is a file format name, FLAC or MP3.
                gettext("Create {format} Version"),
                format = runtime.borrow().conversion_profile().format_name()
            )
        })
    };
    let visibility = {
        let runtime = runtime.clone();
        Rc::new(move |track_ids: &[sustain_app_runtime::TrackId]| {
            let runtime = runtime.borrow();
            track_ids
                .iter()
                .filter_map(|track_id| runtime.library_track(*track_id))
                .any(|track| runtime.can_convert_track(track))
        })
    };
    let runtime = runtime.clone();
    let callback = Rc::new(move |invocation: TrackActionInvocation| {
        let task = {
            let mut runtime = runtime.borrow_mut();
            match runtime.prepare_track_conversion(&invocation.selected_track_ids) {
                Ok(task) => task,
                Err(error) => {
                    runtime.report_track_conversion_error(&error);
                    return;
                }
            }
        };
        let (sender, receiver) = channel();
        std::thread::spawn(move || {
            let outcome = run_track_conversion_task(task, |progress| {
                let _sent = sender.send(WorkerEvent::Progress(progress));
            });
            let _sent = sender.send(WorkerEvent::Finished(outcome));
        });
        poll(receiver, runtime.clone());
    });
    TrackContextAction::create_version(callback, label, visibility)
}

fn poll(receiver: Receiver<WorkerEvent>, runtime: SharedRuntime) {
    glib::timeout_add_local(Duration::from_millis(100), move || {
        let mut latest_progress = None;
        let mut finished = None;
        loop {
            match receiver.try_recv() {
                Ok(WorkerEvent::Progress(progress)) => latest_progress = Some(progress),
                Ok(WorkerEvent::Finished(outcome)) => {
                    finished = Some(outcome);
                    break;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    finished = Some(Err(ApplicationRuntimeError::TrackConversionFailed));
                    break;
                }
            }
        }
        let mut runtime = runtime.borrow_mut();
        if let Some(progress) = latest_progress {
            runtime.update_track_conversion_progress(progress);
        }
        match finished {
            Some(Ok(result)) => {
                runtime.apply_track_conversion_result(result);
                glib::ControlFlow::Break
            }
            Some(Err(error)) => {
                runtime.fail_track_conversion(error);
                glib::ControlFlow::Break
            }
            None => glib::ControlFlow::Continue,
        }
    });
}
