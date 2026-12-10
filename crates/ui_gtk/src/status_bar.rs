// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! The status bar: the view's summary, or the notification that takes its
//! place while one is active, in a single slot (#464).
//!
//! The slot floats above the bottom edge of the content as a frosted pill
//! (#481), centred on it, or on the part of it the summary describes while
//! that part is shown ([`StatusBar::centre_over`]). While it shows the
//! summary it fades out as the pointer comes close, so the row under it can
//! be reached; a notification stays, as it can carry buttons.

use std::{
    cell::{Cell, OnceCell, RefCell},
    rc::Rc,
};

use gtk::prelude::*;
use gtk::{gdk, glib, graphene};
use sustain_app_runtime::{
    ApplicationRuntime, EPHEMERAL_NOTIFICATION_DURATION, NOTIFICATION_TRANSITION, Notification,
    NotificationAction, NotificationId, NotificationKind,
};
use sustain_i18n::{gettext, ngettext, npgettext, pgettext, phrase_list, plural_count, tr_format};

use super::SharedRuntime;
use crate::{backdrop_blur::BackdropBlur, spinner::activity_spinner, track_summary::TrackSummary};

pub(crate) type CancelBackgroundTaskCallback = Rc<dyn Fn()>;
/// Carries out the action a notification offers, when its button is
/// clicked.
pub(crate) type NotificationActionCallback = Rc<dyn Fn(&NotificationAction)>;

/// The pill's corner radius, as `app.css` draws `.status-pill`.
const PILL_CORNER_RADIUS: f32 = 12.0;

/// How far the pill floats above the window's bottom edge.
const PILL_BOTTOM_MARGIN: i32 = 24;

/// How close the pointer comes to the pill before it fades out.
const PILL_APPROACH_DISTANCE: f32 = 8.0;

/// The class of the pill while it has faded out of the pointer's way.
const FADED_CLASS: &str = "faded";

/// The lane's page that shows the view's summary.
const SUMMARY_PAGE: &str = "summary";

/// Read-only model the notification lane renders from. Snapshotted by
/// `StatusBar` while holding a short borrow on the runtime, so the
/// widget code never reaches back into the runtime mid-refresh.
struct NotificationLaneInput {
    notification: Option<Notification>,
    cancelling: bool,
}

#[derive(Clone)]
pub(crate) struct StatusBar {
    inner: Rc<StatusBarInner>,
}

struct StatusBarInner {
    root: gtk::Box,
    summary: gtk::Label,
    lane: NotificationLane,
    /// The frosted surface the pill is drawn on, an overlay child of the
    /// content it floats over. Set once, by [`StatusBar::float_over`].
    layer: OnceCell<BackdropBlur>,
    /// The part of the content the pill centres on while it is shown,
    /// rather than on the whole content. Set once, by
    /// [`StatusBar::centre_over`].
    centre_area: OnceCell<gtk::Widget>,
    /// Whether the pointer is within reach of the pill.
    pointer_near: Cell<bool>,
    /// Whether the view shown has a summary. A view without one, such as
    /// Statistics, shows the pill only while a notification takes its
    /// place.
    has_summary: Cell<bool>,
}

impl StatusBar {
    pub(crate) fn new(
        on_cancel_background_task: CancelBackgroundTaskCallback,
        on_notification_action: NotificationActionCallback,
    ) -> Self {
        let summary = gtk::Label::new(None);
        summary.set_xalign(0.5);
        summary.add_css_class("status-pill-summary");

        let root = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        root.add_css_class("status-pill");
        let lane = NotificationLane::new(
            &summary,
            &root,
            on_cancel_background_task,
            on_notification_action,
        );
        root.append(&lane.widget());

        let status_bar = Self {
            inner: Rc::new(StatusBarInner {
                root,
                summary,
                lane,
                layer: OnceCell::new(),
                centre_area: OnceCell::new(),
                pointer_near: Cell::new(false),
                has_summary: Cell::new(true),
            }),
        };
        status_bar.update_summary(Some(TrackSummary::default()));
        status_bar
    }

    /// Floats the pill over the bottom of `content`, frosted, as a layer
    /// of `overlay`, the overlay over `content`. Call once.
    pub(crate) fn float_over(&self, overlay: &gtk::Overlay, content: &impl IsA<gtk::Widget>) {
        let layer = BackdropBlur::new(&self.inner.root, content);
        layer.add_css_class("status-pill-layer");
        layer.set_halign(gtk::Align::Center);
        layer.set_valign(gtk::Align::End);
        layer.set_margin_bottom(PILL_BOTTOM_MARGIN);
        layer.set_corner_radius(PILL_CORNER_RADIUS);
        overlay.add_overlay(&layer);
        let inner = Rc::downgrade(&self.inner);
        overlay.connect_get_child_position(move |overlay, child| {
            inner.upgrade()?.centred_position(overlay, child)
        });
        self.inner
            .layer
            .set(layer)
            .expect("the status bar floats over one content");

        // Captured on the overlay, so the pointer is followed over the
        // pill too, and over the row under it once the pill lets it
        // through.
        let approach = gtk::EventControllerMotion::new();
        approach.set_propagation_phase(gtk::PropagationPhase::Capture);
        let status_bar = self.clone();
        approach.connect_motion(move |approach, x, y| {
            let near = status_bar
                .inner
                .layer
                .get()
                .and_then(|layer| layer.compute_bounds(&approach.widget()?))
                .is_some_and(|pill| {
                    pill.inset_r(-PILL_APPROACH_DISTANCE, -PILL_APPROACH_DISTANCE)
                        .contains_point(&graphene::Point::new(x as f32, y as f32))
                });
            status_bar.set_pointer_near(near);
        });
        let status_bar = self.clone();
        approach.connect_leave(move |_| status_bar.set_pointer_near(false));
        overlay.add_controller(approach);
    }

    /// Centres the pill on `area`, a part of the content, while `area` is
    /// shown, and on the whole content otherwise. Call
    /// [`Self::relayout`] when `area` moves within the content without the
    /// content changing size. Call once, after [`Self::float_over`].
    pub(crate) fn centre_over(&self, area: &impl IsA<gtk::Widget>) {
        self.inner
            .centre_area
            .set(area.clone().upcast())
            .expect("the pill centres over one area");
        self.relayout();
    }

    /// Places the pill anew, after the area it centres on moved.
    pub(crate) fn relayout(&self) {
        if let Some(overlay) = self.inner.layer.get().and_then(|layer| layer.parent()) {
            overlay.queue_allocate();
        }
    }

    fn set_pointer_near(&self, near: bool) {
        if self.inner.pointer_near.replace(near) != near {
            self.sync_fade();
        }
    }

    /// Fades the pill out of the pointer's way while it shows the summary
    /// and the pointer is near, and lets clicks through to what is under
    /// it; brings it back otherwise. Hides it while it has nothing to show:
    /// no notification, in a view without a summary.
    fn sync_fade(&self) {
        let Some(layer) = self.inner.layer.get() else {
            return;
        };
        layer.set_visible(self.inner.has_summary.get() || self.inner.lane.shows_notification());
        let faded = self.inner.pointer_near.get() && !self.inner.lane.shows_notification();
        if faded {
            layer.add_css_class(FADED_CLASS);
        } else {
            layer.remove_css_class(FADED_CLASS);
        }
        layer.set_can_target(!faded);
    }

    /// Shows `summary`, the shown view's; `None` for a view without one,
    /// where the pill shows only while a notification does.
    pub(crate) fn update_summary(&self, summary: Option<TrackSummary>) {
        if let Some(summary) = summary {
            self.inner.summary.set_text(&library_status_text(
                summary.track_count,
                summary.duration_seconds,
                summary.size_bytes,
            ));
        }
        self.inner.has_summary.set(summary.is_some());
        self.sync_fade();
    }

    /// Subscribe to notification mutations on the runtime so the lane
    /// re-renders whenever a notification is pushed, dismissed, or
    /// expired. Also installs the per-displayed-ephemeral auto-dismiss
    /// timer. Call exactly once per status-bar instance, before the
    /// runtime starts emitting notifications.
    pub(crate) fn attach_to_runtime(&self, runtime: &SharedRuntime) {
        self.refresh_from(&runtime.borrow());
        self.inner.lane.hold_while_pointed_at(runtime);
        let status_bar = self.clone();
        let runtime_for_observer = runtime.clone();
        runtime
            .borrow_mut()
            .set_notification_observer(Box::new(move || {
                // The runtime is mid-borrow when this fires, so defer the
                // render onto the GLib main loop. Multiple notifications
                // in a single tick collapse into multiple idles; the
                // render is idempotent so the redundant calls are cheap.
                let status_bar = status_bar.clone();
                let runtime = runtime_for_observer.clone();
                glib::idle_add_local_once(move || {
                    status_bar.refresh_from(&runtime.borrow());
                    status_bar.inner.lane.install_auto_dismiss(&runtime);
                });
            }));
    }

    fn refresh_from(&self, runtime: &ApplicationRuntime) {
        self.inner.lane.refresh(read_lane_input(runtime));
        self.sync_fade();
    }
}

impl StatusBarInner {
    /// Where `child`, if it is the pill, sits in `overlay`: centred on the
    /// centre area while that is shown, above the bottom edge, and moved
    /// within the content as far as it must be to fit there whole. `None`
    /// leaves the overlay to place it, centred on the whole content. The
    /// overlay allocates its content first, so the area's bounds are
    /// current.
    fn centred_position(
        &self,
        overlay: &gtk::Overlay,
        child: &gtk::Widget,
    ) -> Option<gdk::Rectangle> {
        let layer = self.layer.get()?;
        if child != layer.upcast_ref::<gtk::Widget>() {
            return None;
        }
        let area = self.centre_area.get().filter(|area| area.is_mapped())?;
        let bounds = area.compute_bounds(overlay)?;
        let (_, natural_width, _, _) = layer.measure(gtk::Orientation::Horizontal, -1);
        let width = natural_width.min(overlay.width());
        // The height takes in the pill's margin above the bottom edge.
        let (_, height, _, _) = layer.measure(gtk::Orientation::Vertical, width);
        let centred = bounds.x() as i32 + (bounds.width() as i32 - width) / 2;
        let x = centred.clamp(0, overlay.width() - width);
        Some(gdk::Rectangle::new(
            x,
            overlay.height() - height,
            width,
            height,
        ))
    }
}

fn read_lane_input(runtime: &ApplicationRuntime) -> NotificationLaneInput {
    let notifications = runtime.notifications();
    let notification = notifications
        .current_ephemeral()
        .or_else(|| notifications.current_persistent())
        .cloned();
    NotificationLaneInput {
        notification,
        cancelling: runtime.background_task_cancellation_requested(),
    }
}

/// Pair of alternating slots driven by `gtk::Stack` for the slide
/// transition. Each notification is rendered into the inactive slot,
/// then we switch the visible child — GTK4 animates the swap via its
/// frame clock.
struct NotificationSlot {
    container: gtk::Box,
    spinner: gtk::Image,
    label: gtk::Label,
    action_button: gtk::Button,
    /// The action of the notification the slot shows, for its button.
    action: Rc<RefCell<Option<NotificationAction>>>,
    cancel: gtk::Button,
}

impl NotificationSlot {
    fn new(on_cancel: CancelBackgroundTaskCallback, on_action: NotificationActionCallback) -> Self {
        let container = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        container.add_css_class("notification-slot");
        container.set_halign(gtk::Align::Center);
        // Status role carries an implicit polite live-region semantic in
        // the GTK4 accessibility model, so screen readers announce each
        // notification that lands in the slot without any extra wiring.
        // The summary beside the slots is not announced on each change.
        container.set_accessible_role(gtk::AccessibleRole::Status);

        let spinner = activity_spinner(14);
        spinner.set_visible(false);

        // A body can carry a path or a diagnostic of any length: it is
        // cut to one line no wider than a pill should grow, and read
        // whole on hover.
        let label = gtk::Label::new(None);
        label.set_xalign(0.5);
        label.set_single_line_mode(true);
        label.set_ellipsize(gtk::pango::EllipsizeMode::End);
        label.set_max_width_chars(80);

        let cancel = gtk::Button::with_label(&gettext("Cancel"));
        cancel.add_css_class("task-status-button");
        cancel.set_visible(false);
        cancel.set_tooltip_text(Some(&gettext("Cancel")));
        let cancel_for_click = cancel.clone();
        cancel.connect_clicked(move |_| {
            // Cooperative cancellation: disable the button while the
            // worker winds down so a second click is not misleading.
            cancel_for_click.set_sensitive(false);
            on_cancel();
        });

        let action_button = gtk::Button::new();
        action_button.add_css_class("suggested-action");
        action_button.add_css_class("task-status-button");
        action_button.set_visible(false);
        let action = Rc::new(RefCell::new(None::<NotificationAction>));
        let action_for_click = action.clone();
        action_button.connect_clicked(move |_| {
            let action = action_for_click.borrow().clone();
            if let Some(action) = action {
                on_action(&action);
            }
        });

        container.append(&spinner);
        container.append(&label);
        container.append(&action_button);
        container.append(&cancel);

        Self {
            container,
            spinner,
            label,
            action_button,
            action,
            cancel,
        }
    }

    fn apply(&self, notification: &Notification, cancelling: bool) {
        let is_persistent = matches!(notification.kind, NotificationKind::Persistent { .. });
        let cancellable = matches!(
            notification.kind,
            NotificationKind::Persistent { cancellable: true }
        );

        let label_text = if is_persistent && cancelling {
            gettext("Cancelling...")
        } else {
            notification.body.clone()
        };
        self.label.set_text(&label_text);
        self.label.set_tooltip_text(Some(&label_text));

        self.spinner.set_visible(is_persistent);

        match &notification.action {
            Some(action) => self.action_button.set_label(&action.label()),
            None => self.action_button.set_label(""),
        }
        self.action_button
            .set_visible(notification.action.is_some());
        self.action.replace(notification.action.clone());

        // One button is in the accent: the action, or Cancel on its own.
        if notification.action.is_some() {
            self.cancel.remove_css_class("suggested-action");
            self.cancel.add_css_class("flat");
        } else {
            self.cancel.remove_css_class("flat");
            self.cancel.add_css_class("suggested-action");
        }
        self.cancel.set_visible(cancellable);
        self.cancel.set_sensitive(cancellable && !cancelling);
    }
}

/// Notification renderer. Holds onto the view's summary and two GTK slots
/// wired into a `gtk::Stack`: the summary shows while no notification
/// does, and one notification slides in over the previous one. Also holds
/// the currently-displayed id and the live auto-dismiss timer.
#[derive(Clone)]
struct NotificationLane {
    inner: Rc<NotificationLaneInner>,
}

struct NotificationLaneInner {
    stack: gtk::Stack,
    slot_a: NotificationSlot,
    slot_b: NotificationSlot,
    showing_slot_a: Cell<bool>,
    displayed_id: Cell<Option<NotificationId>>,
    displayed_is_ephemeral: Cell<bool>,
    auto_dismiss_token: RefCell<Option<glib::SourceId>>,
    /// Whether the pointer is over the pill the lane is drawn on: an
    /// ephemeral is held while it is, so it can be read to the end and its
    /// button reached.
    pointer: gtk::EventControllerMotion,
}

impl NotificationLane {
    /// The lane showing `summary` when no notification is up. The pointer
    /// anywhere over `surface`, the pill it is drawn on, holds an
    /// ephemeral.
    fn new(
        summary: &gtk::Label,
        surface: &impl IsA<gtk::Widget>,
        on_cancel: CancelBackgroundTaskCallback,
        on_action: NotificationActionCallback,
    ) -> Self {
        let stack = gtk::Stack::new();
        stack.add_css_class("notification-lane");
        // GTK4's SlideLeft drives the new child in from the right and
        // pushes the previous child out to the left. The frame clock
        // runs the animation, so the main loop is never busy-waiting
        // on a timer. Crossfade-while-sliding is not a GTK4 primitive;
        // a precise slide-plus-fade overlap would need a custom
        // tick_callback animator. The bare slide carries the intent.
        stack.set_transition_type(gtk::StackTransitionType::SlideLeft);
        stack.set_transition_duration(NOTIFICATION_TRANSITION.as_millis() as u32);
        stack.set_hhomogeneous(false);
        stack.set_vhomogeneous(true);
        // Each change eases the slot's width to its new page's over the
        // transition, so the pill grows or shrinks to its content
        // gently.
        stack.set_interpolate_size(true);
        stack.add_named(summary, Some(SUMMARY_PAGE));

        let slot_a = NotificationSlot::new(on_cancel.clone(), on_action.clone());
        let slot_b = NotificationSlot::new(on_cancel, on_action);
        stack.add_named(&slot_a.container, Some("a"));
        stack.add_named(&slot_b.container, Some("b"));
        let pointer = gtk::EventControllerMotion::new();
        surface.add_controller(pointer.clone());

        Self {
            inner: Rc::new(NotificationLaneInner {
                stack,
                slot_a,
                slot_b,
                showing_slot_a: Cell::new(true),
                displayed_id: Cell::new(None),
                displayed_is_ephemeral: Cell::new(false),
                auto_dismiss_token: RefCell::new(None),
                pointer,
            }),
        }
    }

    fn widget(&self) -> gtk::Stack {
        self.inner.stack.clone()
    }

    /// Whether a notification shows in place of the summary.
    fn shows_notification(&self) -> bool {
        self.inner.displayed_id.get().is_some()
    }

    fn refresh(&self, input: NotificationLaneInput) {
        let Some(notification) = input.notification else {
            self.cancel_auto_dismiss();
            self.inner
                .stack
                .set_visible_child_full(SUMMARY_PAGE, gtk::StackTransitionType::Crossfade);
            self.inner.displayed_id.set(None);
            self.inner.displayed_is_ephemeral.set(false);
            // Nothing can reach the slots' actions any more; what they
            // carry, such as a long import report, is let go.
            self.inner.slot_a.action.replace(None);
            self.inner.slot_b.action.replace(None);
            return;
        };

        let is_ephemeral = matches!(notification.kind, NotificationKind::Ephemeral);

        let already_displayed = self.inner.displayed_id.get() == Some(notification.id);

        let inactive_slot = if self.inner.showing_slot_a.get() {
            &self.inner.slot_b
        } else {
            &self.inner.slot_a
        };
        inactive_slot.apply(&notification, input.cancelling);

        if already_displayed {
            // Same notification, possibly with an updated cancelling
            // flag. Re-skin the active slot in place — no transition.
            let active_slot = if self.inner.showing_slot_a.get() {
                &self.inner.slot_a
            } else {
                &self.inner.slot_b
            };
            active_slot.apply(&notification, input.cancelling);
            return;
        }

        let target_name = if self.inner.showing_slot_a.get() {
            "b"
        } else {
            "a"
        };
        // The slide is for "previous notification slides out, new comes
        // in"; in place of the summary there is no previous to slide, so
        // the two cross-fade.
        let replaces_summary = self.inner.displayed_id.get().is_none();
        if replaces_summary {
            self.inner
                .stack
                .set_visible_child_full(target_name, gtk::StackTransitionType::Crossfade);
        } else {
            self.inner.stack.set_visible_child_name(target_name);
        }
        self.inner
            .showing_slot_a
            .set(!self.inner.showing_slot_a.get());
        self.inner.displayed_id.set(Some(notification.id));
        self.inner.displayed_is_ephemeral.set(is_ephemeral);

        self.cancel_auto_dismiss();
    }

    /// Hold the displayed ephemeral while the pointer is over the lane's
    /// surface: its timer stops on entry and starts again, whole, on exit.
    fn hold_while_pointed_at(&self, runtime: &SharedRuntime) {
        let lane = self.clone();
        self.inner.pointer.connect_enter(move |_, _, _| {
            lane.cancel_auto_dismiss();
        });
        let lane = self.clone();
        let runtime = runtime.clone();
        self.inner.pointer.connect_leave(move |_| {
            lane.install_auto_dismiss(&runtime);
        });
    }

    /// Arm a one-shot timer that expires the current ephemeral after
    /// [`EPHEMERAL_NOTIFICATION_DURATION`]. No-op for persistent
    /// notifications, when no notification is displayed, or while the
    /// pointer holds the lane. Called after every refresh so a new
    /// ephemeral picks up its timer; the `displayed_id` check below
    /// makes redundant calls safe.
    fn install_auto_dismiss(&self, runtime: &SharedRuntime) {
        if !self.inner.displayed_is_ephemeral.get() || self.inner.pointer.contains_pointer() {
            return;
        }
        if self.inner.auto_dismiss_token.borrow().is_some() {
            return;
        }
        let Some(target_id) = self.inner.displayed_id.get() else {
            return;
        };
        let runtime = runtime.clone();
        let lane = self.clone();
        let token = glib::timeout_add_local_once(EPHEMERAL_NOTIFICATION_DURATION, move || {
            lane.inner.auto_dismiss_token.replace(None);
            // The currently-displayed head may have changed between
            // scheduling and firing (e.g. the runtime dismissed it
            // some other way). Only expire if the id we armed for is
            // still on display.
            if lane.inner.displayed_id.get() != Some(target_id) {
                return;
            }
            // The runtime may have dismissed it since, ahead of the
            // refresh that tells the lane: it expires `target_id` only.
            runtime
                .borrow_mut()
                .expire_ephemeral_notification(target_id);
        });
        self.inner.auto_dismiss_token.replace(Some(token));
    }

    fn cancel_auto_dismiss(&self) {
        if let Some(token) = self.inner.auto_dismiss_token.replace(None) {
            token.remove();
        }
    }
}

pub(crate) fn library_status_text(
    track_count: usize,
    duration_seconds: u64,
    size_bytes: u64,
) -> String {
    phrase_list(&[
        songs_text(track_count),
        duration_text(duration_seconds),
        file_size_text(size_bytes),
    ])
}

/// "{count} songs", the library's track count in its grouped form.
pub(crate) fn songs_text(track_count: usize) -> String {
    tr_format!(
        npgettext(
            "count of songs",
            "{count} song",
            "{count} songs",
            plural_count(track_count)
        ),
        count = grouped(track_count as u64)
    )
}

pub(crate) fn duration_text(duration_seconds: u64) -> String {
    let hours = duration_seconds / 3_600;
    if hours >= 24 {
        let days = hours / 24;
        tr_format!(
            ngettext("{count} day", "{count} days", plural_count_u64(days)),
            count = grouped(days)
        )
    } else if hours >= 1 {
        tr_format!(
            ngettext("{count} hour", "{count} hours", plural_count_u64(hours)),
            count = hours
        )
    } else {
        let minutes = duration_seconds / 60;
        tr_format!(
            ngettext(
                "{count} minute",
                "{count} minutes",
                plural_count_u64(minutes)
            ),
            count = minutes
        )
    }
}

pub(crate) fn file_size_text(size_bytes: u64) -> String {
    const MB: u64 = 1_000_000;
    const GB: u64 = 1_000_000_000;

    if size_bytes >= GB {
        // Translators: a size in gigabytes; use your language's unit symbol.
        tr_format!(gettext("{size} GB"), size = grouped(size_bytes / GB))
    } else {
        // Translators: a size in megabytes; use your language's unit symbol.
        tr_format!(gettext("{size} MB"), size = grouped(size_bytes / MB))
    }
}

/// `value` with its thousands grouped by the language's separator
/// (`49295` → `"49,295"` in English).
pub(crate) fn grouped(value: u64) -> String {
    // Translators: groups the thousands of a large number, as in "49,295".
    // Use your language's separator, such as "." or a narrow no-break space.
    let separator = pgettext("thousands separator", ",");
    let digits = value.to_string();
    let mut text = String::with_capacity(digits.len() + digits.len() / 3 * separator.len());
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            text.push_str(&separator);
        }
        text.push(digit);
    }
    text
}

/// [`plural_count`] for a `u64` count.
pub(crate) fn plural_count_u64(count: u64) -> u32 {
    u32::try_from(count).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use sustain_app_runtime::{
        ImportFailureReport, NotificationAction, NotificationCategory, NotificationSeverity,
    };

    use super::*;
    use crate::test_support::{descendants, runtime_with_tracks, with_gtk};

    #[test]
    fn a_notification_offering_an_action_shows_a_button_that_carries_it_out() {
        with_gtk(|| {
            let carried_out = Rc::new(RefCell::new(Vec::<NotificationAction>::new()));
            let carried_out_by_click = carried_out.clone();
            let status_bar = StatusBar::new(
                Rc::new(|| {}),
                Rc::new(move |action| carried_out_by_click.borrow_mut().push(action.clone())),
            );
            let runtime = runtime_with_tracks(Vec::new());
            status_bar.attach_to_runtime(&runtime);
            let action = NotificationAction::ShowImportFailures(ImportFailureReport {
                failures: Vec::new().into(),
                import_finished: true,
            });

            runtime.borrow_mut().push_actionable_ephemeral_notification(
                NotificationCategory::LibraryImport,
                NotificationSeverity::Info,
                "Imported 1 track; 1 failed".to_owned(),
                action.clone(),
            );
            let shown_button = || {
                descendants(status_bar.inner.root.upcast_ref())
                    .into_iter()
                    .filter_map(|widget| widget.downcast::<gtk::Button>().ok())
                    .find(|button| {
                        button.label().as_deref() == Some("Details…")
                            && button.is_child_visible()
                            && button.is_visible()
                            && button.parent().is_some_and(|slot| slot.is_child_visible())
                    })
            };
            let context = glib::MainContext::default();
            let deadline = Instant::now() + Duration::from_secs(5);
            while shown_button().is_none() && Instant::now() < deadline {
                context.iteration(false);
            }
            shown_button()
                .expect("the lane shows the action's button")
                .emit_clicked();

            assert_eq!(*carried_out.borrow(), [action]);
        });
    }

    /// A notification shows in the summary's place, and gives it back once
    /// it is dismissed (#464).
    #[test]
    fn a_notification_takes_the_summarys_place_until_it_goes() {
        with_gtk(|| {
            let status_bar = StatusBar::new(Rc::new(|| {}), Rc::new(|_| {}));
            let runtime = runtime_with_tracks(Vec::new());
            status_bar.attach_to_runtime(&runtime);
            let lane = status_bar.inner.lane.widget();
            let context = glib::MainContext::default();
            assert_eq!(lane.visible_child_name().as_deref(), Some(SUMMARY_PAGE));

            let id = runtime.borrow_mut().push_persistent_notification(
                NotificationCategory::LibraryImport,
                NotificationSeverity::Info,
                "Importing".to_owned(),
                false,
            );
            while context.iteration(false) {}
            assert_ne!(lane.visible_child_name().as_deref(), Some(SUMMARY_PAGE));

            runtime.borrow_mut().dismiss_notification(id);
            while context.iteration(false) {}
            assert_eq!(lane.visible_child_name().as_deref(), Some(SUMMARY_PAGE));
        });
    }

    /// In a view without a summary the pill shows only while a
    /// notification does.
    #[test]
    fn a_view_without_a_summary_shows_the_pill_only_for_a_notification() {
        with_gtk(|| {
            let status_bar = StatusBar::new(Rc::new(|| {}), Rc::new(|_| {}));
            let runtime = runtime_with_tracks(Vec::new());
            status_bar.attach_to_runtime(&runtime);
            let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
            let overlay = gtk::Overlay::new();
            overlay.set_child(Some(&content));
            status_bar.float_over(&overlay, &content);
            let layer = status_bar.inner.layer.get().expect("the pill floats");
            let context = glib::MainContext::default();
            assert!(layer.is_visible(), "a summary shows");

            status_bar.update_summary(None);
            assert!(!layer.is_visible(), "no summary, no notification");

            let id = runtime.borrow_mut().push_persistent_notification(
                NotificationCategory::LibraryImport,
                NotificationSeverity::Info,
                "Importing".to_owned(),
                false,
            );
            while context.iteration(false) {}
            assert!(layer.is_visible(), "the notification shows");

            runtime.borrow_mut().dismiss_notification(id);
            while context.iteration(false) {}
            assert!(!layer.is_visible(), "hidden again once it goes");

            status_bar.update_summary(Some(TrackSummary::default()));
            assert!(layer.is_visible(), "a view with a summary shows it");
        });
    }

    /// The pill centres on the area it is told to while that area is shown,
    /// and on the whole content while it is not (#480).
    #[test]
    fn the_pill_centres_on_its_area_while_it_is_shown() {
        with_gtk(|| {
            let status_bar = StatusBar::new(Rc::new(|| {}), Rc::new(|_| {}));
            let list = gtk::Box::new(gtk::Orientation::Vertical, 0);
            list.set_size_request(300, -1);
            let area = gtk::Box::new(gtk::Orientation::Vertical, 0);
            area.set_hexpand(true);
            let content = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            content.append(&list);
            content.append(&area);
            let overlay = gtk::Overlay::new();
            overlay.set_child(Some(&content));
            status_bar.float_over(&overlay, &content);
            status_bar.centre_over(&area);
            let window = gtk::Window::new();
            window.set_default_size(1000, 400);
            window.set_child(Some(&overlay));
            window.present();
            let pill_centre = || {
                let context = glib::MainContext::default();
                let deadline = Instant::now() + Duration::from_millis(500);
                while Instant::now() < deadline {
                    context.iteration(false);
                }
                let layer = &status_bar.inner.layer.get().expect("the pill floats");
                let bounds = layer.compute_bounds(&overlay).expect("the pill is placed");
                (bounds.x() + bounds.width() / 2.0).round() as i32
            };

            // Within a pixel: an odd width leaves half a pixel to round.
            let centre = pill_centre();
            let width = overlay.width();
            let area_centre = 300 + (width - 300) / 2;
            assert!(
                (centre - area_centre).abs() <= 1,
                "centred on the area: {centre}, not {area_centre}"
            );

            area.set_visible(false);
            let centre = pill_centre();
            assert!(
                (centre - width / 2).abs() <= 1,
                "centred on the content: {centre}, not {}",
                width / 2
            );
            window.destroy();
        });
    }

    /// A notification naming a long path does not make the status bar,
    /// and the window holding it, wider than a short one does; its whole
    /// text is a hover away (#348).
    #[test]
    fn a_long_notification_does_not_widen_the_status_bar() {
        with_gtk(|| {
            let status_bar = StatusBar::new(Rc::new(|| {}), Rc::new(|_| {}));
            let runtime = runtime_with_tracks(Vec::new());
            status_bar.attach_to_runtime(&runtime);
            let minimum_width = || {
                status_bar
                    .inner
                    .root
                    .measure(gtk::Orientation::Horizontal, -1)
                    .0
            };
            let body = format!(
                "Could not plan the device sync: /media/stick/{}: File name too long",
                "Music/".repeat(60)
            );
            let shown_label = || {
                descendants(status_bar.inner.root.upcast_ref())
                    .into_iter()
                    .filter_map(|widget| widget.downcast::<gtk::Label>().ok())
                    .find(|label| label.text() == body.as_str())
            };

            let short = runtime.borrow_mut().push_ephemeral_notification(
                NotificationCategory::DeviceSyncPlanning,
                NotificationSeverity::Warning,
                "Short".to_owned(),
            );
            let context = glib::MainContext::default();
            while context.iteration(false) {}
            let short_width = minimum_width();
            runtime.borrow_mut().dismiss_notification(short);
            runtime.borrow_mut().push_ephemeral_notification(
                NotificationCategory::DeviceSyncPlanning,
                NotificationSeverity::Warning,
                body.clone(),
            );
            let deadline = Instant::now() + Duration::from_secs(5);
            while shown_label().is_none() && Instant::now() < deadline {
                context.iteration(false);
            }

            let label = shown_label().expect("the lane shows the long notification");
            assert_eq!(label.tooltip_text().as_deref(), Some(body.as_str()));
            assert!(
                minimum_width() <= short_width,
                "{} > {short_width}",
                minimum_width()
            );
        });
    }

    #[test]
    fn large_figures_group_their_thousands() {
        assert_eq!(grouped(0), "0");
        assert_eq!(grouped(999), "999");
        assert_eq!(grouped(1_000), "1,000");
        assert_eq!(grouped(49_295), "49,295");
        assert_eq!(grouped(1_234_567), "1,234,567");
        assert_eq!(
            library_status_text(10_265, 2_592_000_000, 1_234_000_000_000),
            "10,265 songs, 30,000 days, 1,234 GB"
        );
    }

    #[test]
    fn library_status_uses_hours_and_megabytes_for_small_libraries() {
        assert_eq!(
            library_status_text(2, 7_200, 250_000_000),
            "2 songs, 2 hours, 250 MB"
        );
    }

    #[test]
    fn library_status_uses_minutes_when_under_an_hour() {
        assert_eq!(
            library_status_text(3, 1_800, 12_000_000),
            "3 songs, 30 minutes, 12 MB"
        );
    }

    #[test]
    fn library_status_uses_singular_minute_for_a_single_minute() {
        assert_eq!(
            library_status_text(1, 60, 1_000_000),
            "1 song, 1 minute, 1 MB"
        );
    }

    #[test]
    fn library_status_uses_days_and_gigabytes_for_large_libraries() {
        assert_eq!(
            library_status_text(1, 172_800, 3_000_000_000),
            "1 song, 2 days, 3 GB"
        );
    }
}
