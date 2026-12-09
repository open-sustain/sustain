// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! The device-sync panel shown in the main content column when a device
//! is selected in the DEVICES sidebar section (issues #23 / #24).
//!
//! Layout (#481): a frosted header identifies the device (its icon, name
//! and mount path), switches its on-drive format, and shows what that
//! format adds: the Pioneer export's analysis coverage, or the folder
//! format's files-per-folder cap. Under it the playlist and artist check
//! lists share the width, split by a hairline, and scroll under the
//! header. A fixed bottom bar carries the disk-occupation bar (how much of
//! the device the ticked content would occupy), the "Sync entire library"
//! tick where the format allows it, and the `Forget device` / `Sync`
//! actions. All mutations go through the command controller; all progress
//! flows through the runtime's notification lane, so the panel never
//! schedules its own timers or pokes the status pill.

mod checklist;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk::prelude::*;
use gtk::{gdk, glib};

use sustain_app_runtime::{
    ApplicationCommand, CollationKey, ConnectedDevice, DeviceAnalysisReadiness, DeviceLayout,
    DeviceSyncPlanState, FilesPerFolderCap, PlaylistItem, SyncPlan, sync_blocker_text,
};
use sustain_i18n::{gettext, ngettext, npgettext, pgettext, phrase_list, plural_count, tr_format};

use crate::SharedRuntime;
use crate::backdrop_blur::BackdropBlur;
use crate::command_controller::SharedCommandController;
use crate::sidebar::{device_kind_icon, playlist_item_icon};
use checklist::{ChecklistEntry, checklist};

/// Recomputes the status-bar track/duration/size summary for the device
/// view. Supplied by the main window, which knows the status bar.
type SummaryRefresh = Rc<dyn Fn()>;
type DeviceForgottenCallback = Rc<dyn Fn()>;

#[derive(Clone)]
pub(crate) struct DeviceSyncPanel {
    root: gtk::Box,
    /// The header over the check lists; fills the height above the bottom
    /// bar.
    body: gtk::Box,
    /// Fixed footer, outside the body: the occupation bar, the "Sync
    /// entire library" tick and the actions, each in its own slot.
    bottom_bar: BottomBar,
    /// The device currently rendered, so the status-bar summary can be
    /// computed for it while the device view is visible.
    current_device: Rc<RefCell<Option<ConnectedDevice>>>,
    current_device_connected: Rc<Cell<bool>>,
    /// Recomputes the status-bar track/duration/size summary. Fired on
    /// show, selection toggle, and forget so the summary tracks the
    /// device's selected content instead of a stale earlier view.
    on_summary_refresh: Rc<RefCell<Option<SummaryRefresh>>>,
    /// Leaves the device view once the device it shows has been
    /// forgotten, as an unplug does.
    on_device_forgotten: Rc<RefCell<Option<DeviceForgottenCallback>>>,
    /// The Pioneer analysis coverage in the header, when the current view
    /// shows a Pioneer device. Held so a background analysis completion can
    /// refill it in place without rebuilding the panel. `None` for other
    /// layouts (or no device shown).
    readiness_section: Rc<RefCell<Option<gtk::Box>>>,
    /// Set while an analysis-driven readiness refresh is already queued for
    /// the next idle, so a burst of per-track completions collapses into a
    /// single recompute instead of one O(selection) pass per track.
    readiness_refresh_queued: Rc<Cell<bool>>,
    runtime: SharedRuntime,
    command_controller: SharedCommandController,
}

impl DeviceSyncPanel {
    pub(crate) fn new(runtime: SharedRuntime, command_controller: SharedCommandController) -> Self {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        root.add_css_class("device-sync-panel");
        root.set_hexpand(true);
        root.set_vexpand(true);

        // The check lists inside the body fill the leftover height and
        // scroll themselves, so the body itself does not scroll.
        let body = gtk::Box::new(gtk::Orientation::Vertical, 0);
        body.set_hexpand(true);
        body.set_vexpand(true);
        root.append(&body);

        let bottom_bar = BottomBar::new();
        root.append(&bottom_bar.root);

        Self {
            root,
            body,
            bottom_bar,
            current_device: Rc::new(RefCell::new(None)),
            current_device_connected: Rc::new(Cell::new(false)),
            on_summary_refresh: Rc::new(RefCell::new(None)),
            on_device_forgotten: Rc::new(RefCell::new(None)),
            readiness_section: Rc::new(RefCell::new(None)),
            readiness_refresh_queued: Rc::new(Cell::new(false)),
            runtime,
            command_controller,
        }
    }

    pub(crate) fn widget(&self) -> &gtk::Box {
        &self.root
    }

    /// Shared handle to the currently-rendered device, so the status-bar
    /// summary callback can resolve its selected tracks while the device
    /// view is visible.
    pub(crate) fn current_device_cell(&self) -> Rc<RefCell<Option<ConnectedDevice>>> {
        self.current_device.clone()
    }

    /// The device the panel is currently rendering, if any — so the main
    /// window can tell when the device backing a visible sync view has been
    /// unplugged and leave that view.
    pub(crate) fn shown_device(&self) -> Option<ConnectedDevice> {
        self.current_device.borrow().clone()
    }

    /// Install the callback that recomputes the status-bar summary. The
    /// panel fires it whenever the device's selected content changes.
    pub(crate) fn set_summary_refresh(&self, refresh: SummaryRefresh) {
        self.on_summary_refresh.replace(Some(refresh));
    }

    /// Install what the panel runs once the device it shows has been
    /// forgotten: the view has nothing left to show for it.
    pub(crate) fn set_device_forgotten_callback(&self, callback: DeviceForgottenCallback) {
        self.on_device_forgotten.replace(Some(callback));
    }

    fn fire_summary_refresh(&self) {
        if let Some(refresh) = self.on_summary_refresh.borrow().as_ref() {
            refresh();
        }
    }

    /// Render the panel for `device`, ensuring its saved-config row
    /// exists first so configuration commands have something to update.
    /// Call only once the content stack is already showing the device
    /// page, so the summary refresh resolves to the device's content.
    pub(crate) fn show_device(&self, device: ConnectedDevice) {
        let _ = self.runtime.borrow().ensure_device_config(&device);
        self.runtime.borrow_mut().request_device_sync_plan(&device);
        self.current_device.replace(Some(device.clone()));
        self.current_device_connected.set(true);
        self.rebuild(&device);
        self.fire_summary_refresh();
    }

    pub(crate) fn connected_devices_changed(&self, devices: &[ConnectedDevice]) {
        let Some(current) = self.current_device.borrow().clone() else {
            return;
        };
        let connected = devices.iter().find(|device| device.id == current.id);
        match connected {
            Some(device)
                if !self.current_device_connected.get()
                    || device.target != current.target
                    || device.volume_id != current.volume_id =>
            {
                self.show_device(device.clone());
            }
            Some(_) => {}
            None if self.current_device_connected.replace(false) => {
                self.runtime.borrow_mut().invalidate_device_sync_plan();
                self.refresh_bottom_bar(&current);
            }
            None => {}
        }
    }

    pub(crate) fn refresh_plan(&self) {
        if !self.root.is_mapped() || !self.current_device_connected.get() {
            return;
        }
        if let Some(device) = self.current_device.borrow().clone() {
            self.refresh_bottom_bar(&device);
        }
    }

    /// Plan the shown device afresh if its sync is blocked. What blocks it
    /// is resolved outside Sustain — the disclaimer asks the user to
    /// remove a folder from the drive — so the window regaining focus is
    /// when the user may have done so.
    pub(crate) fn recheck_blocked_plan(&self) {
        let blocked = self.current_device.borrow().as_ref().is_some_and(|device| {
            matches!(
                self.runtime.borrow().device_sync_plan_state(device),
                DeviceSyncPlanState::Ready(snapshot)
                    if snapshot.plan.as_ref().is_some_and(|plan| plan.blocker.is_some())
            )
        });
        if blocked {
            self.replan();
        }
    }

    /// Plan the shown device afresh, if the panel shows a connected one.
    pub(crate) fn replan(&self) {
        if !self.root.is_mapped() || !self.current_device_connected.get() {
            return;
        }
        if let Some(device) = self.current_device.borrow().clone() {
            self.request_plan(&device);
            self.refresh_bottom_bar(&device);
        }
    }

    fn request_plan(&self, device: &ConnectedDevice) {
        self.runtime.borrow_mut().request_device_sync_plan(device);
    }

    fn clear(container: &gtk::Box) {
        while let Some(child) = container.first_child() {
            container.remove(&child);
        }
    }

    fn rebuild(&self, device: &ConnectedDevice) {
        Self::clear(&self.body);
        // The readiness box belongs to the view we are about to discard;
        // `pioneer_readiness` re-establishes it for Pioneer layouts.
        self.readiness_section.replace(None);

        let config = self
            .runtime
            .borrow()
            .device_config(&device.id)
            .unwrap_or_else(|| sustain_app_runtime::SyncDevice {
                id: device.id.clone(),
                label: device.label.clone(),
                kind: device.kind,
                layout: DeviceLayout::default_for(device.kind),
                sub_path: sustain_app_runtime::DeviceRelativePath::root(),
                files_per_folder_cap: FilesPerFolderCap::Unlimited,
                sync_entire_library: false,
                volume_id: device.volume_id.clone(),
            });

        let lists = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        lists.add_css_class("device-sync-lists");
        lists.set_homogeneous(true);
        lists.set_vexpand(true);
        lists.append(&self.build_playlist_list(device));
        let artists = self.build_artist_list(device);
        artists.add_css_class("device-sync-artists");
        lists.append(&artists);

        let header = self.build_header(device, &config);
        let frosted_header = BackdropBlur::new(&header, &lists);
        frosted_header.set_valign(gtk::Align::Start);
        let page = gtk::Overlay::new();
        page.set_child(Some(&lists));
        page.add_overlay(&frosted_header);
        self.body.append(&page);

        self.bottom_bar.show_entire_library(
            config
                .layout
                .holds_tracks_outside_playlists()
                .then(|| self.entire_library_tick(device, config.sync_entire_library)),
        );
        self.refresh_bottom_bar(device);
    }

    /// The header, [`DEVICE_HEADER_HEIGHT`] tall: the device's identity at
    /// the start, its on-drive format in the centre, what that format adds
    /// at the end, and under them the titles of the two check lists.
    fn build_header(
        &self,
        device: &ConnectedDevice,
        config: &sustain_app_runtime::SyncDevice,
    ) -> gtk::Box {
        let top = gtk::CenterBox::new();
        top.add_css_class("device-sync-header-top");
        top.set_start_widget(Some(&device_identity(device, &config.label)));
        top.set_center_widget(Some(&self.format_switch(device, config)));
        match config.layout {
            DeviceLayout::FolderPerPlaylist => top.set_end_widget(Some(
                &self.folder_cap_choice(device, config.files_per_folder_cap),
            )),
            DeviceLayout::Pioneer => {
                top.set_end_widget(Some(&self.pioneer_readiness(device)));
            }
            DeviceLayout::M3u | DeviceLayout::Ipod => {}
        }

        let titles = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        titles.set_homogeneous(true);
        titles.append(&section_label(&gettext("Playlists to sync")));
        titles.append(&section_label(&gettext("Artists to sync")));

        let header = gtk::Box::new(gtk::Orientation::Vertical, 0);
        header.add_css_class("device-sync-header");
        header.set_height_request(DEVICE_HEADER_HEIGHT);
        top.set_vexpand(true);
        header.append(&top);
        header.append(&titles);
        header
    }

    /// The device's on-drive formats as a row of toggle buttons, the
    /// current one checked. Choosing another saves it and rebuilds the
    /// panel for it.
    fn format_switch(
        &self,
        device: &ConnectedDevice,
        config: &sustain_app_runtime::SyncDevice,
    ) -> gtk::Box {
        let switch = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        switch.add_css_class("segmented-switch");
        switch.set_valign(gtk::Align::Center);
        switch.update_property(&[gtk::accessible::Property::Label(&gettext(
            "On-drive format",
        ))]);
        let mut anchor: Option<gtk::ToggleButton> = None;
        for &layout in DeviceLayout::offered_for(config.kind) {
            let button = gtk::ToggleButton::with_label(layout.label());
            match &anchor {
                Some(first) => button.set_group(Some(first)),
                None => anchor = Some(button.clone()),
            }
            // Set state before wiring the handler so this construction-time
            // activation does not dispatch a redundant command.
            button.set_active(layout == config.layout);
            {
                let panel = self.clone();
                let device = device.clone();
                button.connect_toggled(move |button| {
                    // A group emits two toggles per switch (off + on); act
                    // only on the one that became active.
                    if button.is_active() {
                        if panel.command_controller.dispatch_succeeded(
                            ApplicationCommand::SetDeviceLayout {
                                device_id: device.id.clone(),
                                layout,
                            },
                        ) {
                            panel.request_plan(&device);
                        }
                        panel.rebuild(&device);
                    }
                });
            }
            switch.append(&button);
        }
        switch
    }

    /// The tick that sends every library track, as iTunes' "Entire music
    /// library" did. The ticked playlists and artists keep choosing the
    /// playlists written, so the lists stay live beside it.
    fn entire_library_tick(&self, device: &ConnectedDevice, current: bool) -> gtk::CheckButton {
        let tick = gtk::CheckButton::with_label(&gettext("Sync entire library"));
        tick.set_tooltip_text(Some(&gettext(
            "Ticked playlists and artists still go as playlists.",
        )));
        // Set state before wiring the handler so this construction-time
        // activation does not dispatch a redundant command.
        tick.set_active(current);
        let panel = self.clone();
        let device = device.clone();
        tick.connect_toggled(move |tick| {
            if panel.command_controller.dispatch_succeeded(
                ApplicationCommand::SetDeviceSyncEntireLibrary {
                    device_id: device.id.clone(),
                    enabled: tick.is_active(),
                },
            ) {
                panel.request_plan(&device);
            }
            panel.refresh_selection_derived(&device);
            panel.fire_summary_refresh();
        });
        tick
    }

    /// How many files a folder holds before the folder format chunks it
    /// into numbered subfolders.
    fn folder_cap_choice(&self, device: &ConnectedDevice, current: FilesPerFolderCap) -> gtk::Box {
        let caps = FilesPerFolderCap::ALL;
        let labels = caps.map(FilesPerFolderCap::label);
        let choice = gtk::DropDown::from_strings(&labels);
        choice.set_valign(gtk::Align::Center);
        // Set before wiring the handler so this construction-time choice
        // does not dispatch a redundant command.
        if let Some(position) = caps.iter().position(|cap| *cap == current) {
            choice.set_selected(position as u32);
        }
        {
            let panel = self.clone();
            let device = device.clone();
            choice.connect_selected_notify(move |choice| {
                let Some(&cap) = caps.get(choice.selected() as usize) else {
                    return;
                };
                if panel.command_controller.dispatch_succeeded(
                    ApplicationCommand::SetDeviceFilesPerFolderCap {
                        device_id: device.id.clone(),
                        cap,
                    },
                ) {
                    panel.request_plan(&device);
                    panel.refresh_selection_derived(&device);
                }
            });
        }

        let label = gtk::Label::new(Some(&gettext("Files per folder")));
        label.add_css_class("dim-label");
        label.set_mnemonic_widget(Some(&choice));
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        row.set_tooltip_text(Some(&gettext("Before chunking into numbered subfolders.")));
        row.append(&label);
        row.append(&choice);
        row
    }

    /// The Pioneer export's analysis coverage, held so a background
    /// analysis completion can refill it in place (see
    /// [`Self::refresh_readiness`]).
    fn pioneer_readiness(&self, device: &ConnectedDevice) -> gtk::Box {
        let section = gtk::Box::new(gtk::Orientation::Vertical, 0);
        section.set_valign(gtk::Align::Center);
        self.populate_pioneer_readiness(&section, device);
        self.readiness_section.replace(Some(section.clone()));
        section
    }

    /// Fill (or refill) the Pioneer analysis coverage: one entry per
    /// metric — BPM, Key, Waveform, Beat grid — two by two. We surface only
    /// what is complete vs missing; a total count is noise here. The
    /// Analyse action lives in the bottom bar (see
    /// [`Self::refresh_bottom_bar`]).
    fn populate_pioneer_readiness(&self, section: &gtk::Box, device: &ConnectedDevice) {
        Self::clear(section);
        let readiness = self.runtime.borrow().device_analysis_readiness(&device.id);
        let grid = gtk::Grid::new();
        grid.set_row_spacing(6);
        grid.set_column_spacing(24);
        let metrics = [
            (
                "sustain-bpm-symbolic",
                gettext("BPM"),
                readiness.missing_bpm,
            ),
            (
                "sustain-waveform-symbolic",
                gettext("Waveform"),
                readiness.missing_waveform,
            ),
            (
                "sustain-key-symbolic",
                pgettext("musical key", "Key"),
                readiness.missing_key,
            ),
            (
                "sustain-beat-grid-symbolic",
                gettext("Beat grid"),
                readiness.missing_beat_grid,
            ),
        ];
        for (index, (icon, name, missing)) in metrics.into_iter().enumerate() {
            let (column, row) = ((index % 2) as i32, (index / 2) as i32);
            grid.attach(&analysis_status(icon, &name, missing), column, row, 1, 1);
        }
        section.append(&grid);
    }

    /// Refill every part of the view that derives from the current
    /// selection and analysis state: the Pioneer readiness rows (when a
    /// Pioneer device is shown) and the bottom bar (occupation meter +
    /// pre-sync warning, both of which read the live counts). One entry
    /// point so a selection toggle and a background analysis completion
    /// can never refresh one fragment and forget the other.
    fn refresh_selection_derived(&self, device: &ConnectedDevice) {
        if let Some(section) = self.readiness_section.borrow().clone() {
            self.populate_pioneer_readiness(&section, device);
        }
        self.refresh_bottom_bar(device);
    }

    /// Recompute readiness after a background analysis run touches a track,
    /// so the BPM/Key/Waveform rows and the pre-sync warning track reality
    /// as the run progresses. A cheap no-op unless a Pioneer device view is
    /// actually on screen. The recompute is coalesced onto the next idle so
    /// a sweep of many completions costs one O(selection) pass, not one per
    /// track.
    pub(crate) fn refresh_readiness(&self) {
        if !self.root.is_mapped() || self.readiness_section.borrow().is_none() {
            return;
        }
        if self.readiness_refresh_queued.replace(true) {
            return;
        }
        let panel = self.clone();
        glib::idle_add_local_once(move || {
            panel.readiness_refresh_queued.set(false);
            // The view may have changed between scheduling and now.
            if !panel.root.is_mapped() || panel.readiness_section.borrow().is_none() {
                return;
            }
            if let Some(device) = panel.current_device.borrow().clone() {
                panel.refresh_selection_derived(&device);
            }
        });
    }

    /// The playlists to sync, in the sidebar's order, each ticked one
    /// ending with how many tracks it sends.
    fn build_playlist_list(&self, device: &ConnectedDevice) -> gtk::Widget {
        let runtime = self.runtime.borrow();
        let selected: std::collections::HashSet<PlaylistItem> =
            runtime.device_selection(&device.id).into_iter().collect();
        let track_counts = runtime.playlist_item_track_counts();
        // The sidebar's order, folders left out: a folder is not synced
        // itself, only the playlists in it.
        let entries: Vec<ChecklistEntry<PlaylistItem>> = runtime
            .playlist_tree()
            .depth_first()
            .into_iter()
            .filter(|node| !matches!(node.item, PlaylistItem::Folder(_)))
            .map(|node| ChecklistEntry {
                key: node.item,
                name: node.name.clone(),
                icon: playlist_item_icon(node.item),
                track_count: track_counts.get(&node.item).copied().unwrap_or(0),
            })
            .collect();
        drop(runtime);

        if entries.is_empty() {
            return empty_list(&gettext("No playlists yet. Create a playlist to sync it."));
        }

        let panel = self.clone();
        let device = device.clone();
        under_header(checklist(entries, selected, move |selection| {
            if panel
                .command_controller
                .dispatch_succeeded(ApplicationCommand::SetDeviceSelection {
                    device_id: device.id.clone(),
                    selection,
                })
            {
                panel.request_plan(&device);
            }
            // The new selection changes occupation, the Sync action, the
            // Pioneer readiness counts and the status-pill summary — refresh
            // all of them in place, never touching this checklist.
            panel.refresh_selection_derived(&device);
            panel.fire_summary_refresh();
        }))
    }

    /// The library's artists to sync, each ticked one ending with how
    /// many tracks it sends.
    fn build_artist_list(&self, device: &ConnectedDevice) -> gtk::Widget {
        let runtime = self.runtime.borrow();
        let saved = runtime.device_artist_selection(&device.id);
        let artists = runtime.distinct_artists();
        let track_counts = runtime.artist_track_counts();
        drop(runtime);
        let selected = ticked_artists(&artists, &saved);
        let entries: Vec<ChecklistEntry<String>> = artists
            .into_iter()
            .map(|artist| ChecklistEntry {
                track_count: track_counts
                    .get(&CollationKey::new(&artist))
                    .copied()
                    .unwrap_or(0),
                name: artist.clone(),
                key: artist,
                icon: ARTIST_ICON,
            })
            .collect();

        if entries.is_empty() {
            return empty_list(&gettext(
                "No artists yet. Add music with artist tags to sync by artist.",
            ));
        }

        let panel = self.clone();
        let device = device.clone();
        under_header(checklist(entries, selected, move |artists| {
            if panel.command_controller.dispatch_succeeded(
                ApplicationCommand::SetDeviceArtistSelection {
                    device_id: device.id.clone(),
                    artists,
                },
            ) {
                panel.request_plan(&device);
            }
            panel.refresh_selection_derived(&device);
            panel.fire_summary_refresh();
        }))
    }

    /// (Re)fill the bottom bar from the current plan + device capacity.
    /// Safe to call from a playlist toggle: it only touches the bottom
    /// bar, never the checklist the toggle came from.
    fn refresh_bottom_bar(&self, device: &ConnectedDevice) {
        Self::clear(&self.bottom_bar.meter);
        Self::clear(&self.bottom_bar.actions);

        let runtime = self.runtime.borrow();
        let plan_state = runtime.device_sync_plan_state(device);
        // Pioneer hardware reads BPM/key/waveforms/beat grids from the
        // export, so warn before syncing a selection that has gaps. Other
        // layouts carry no such data, so the readiness is irrelevant and
        // left at zero.
        let is_pioneer = runtime
            .device_config(&device.id)
            .map(|config| config.layout == DeviceLayout::Pioneer)
            .unwrap_or(false);
        let readiness = if is_pioneer {
            runtime.device_analysis_readiness(&device.id)
        } else {
            DeviceAnalysisReadiness::default()
        };
        drop(runtime);

        let connected = self.current_device_connected.get();
        let (plan, capacity, pending) = match plan_state {
            DeviceSyncPlanState::Ready(snapshot) if connected => {
                (snapshot.plan, Some(snapshot.capacity), false)
            }
            DeviceSyncPlanState::Pending if connected => (None, None, true),
            DeviceSyncPlanState::Unavailable
            | DeviceSyncPlanState::Pending
            | DeviceSyncPlanState::Ready(_) => (None, None, false),
        };
        let selected_bytes = plan.as_ref().map(|p| p.bytes_total).unwrap_or(0);
        let total_bytes = capacity.map(|c| c.total_bytes).unwrap_or(0);
        let available_bytes = capacity.map(|c| c.available_bytes).unwrap_or(0);
        let needed_bytes = plan.as_ref().map(|p| p.bytes_to_copy).unwrap_or(0);
        let over_capacity = total_bytes > 0 && needed_bytes > available_bytes;

        let (fraction, text) = if !connected {
            (0.0, gettext("Device disconnected"))
        } else if pending {
            (0.0, gettext("Calculating device sync plan..."))
        } else if capacity.is_none() {
            // Why, if the planner said, reached the user as a notification.
            (0.0, gettext("Device sync plan unavailable"))
        } else if total_bytes == 0 {
            (0.0, gettext("Device capacity unavailable"))
        } else if over_capacity {
            (
                1.0,
                tr_format!(
                    gettext("Not enough space — {needed} needed, {free} free"),
                    needed = human_bytes(needed_bytes),
                    free = human_bytes(available_bytes)
                ),
            )
        } else {
            (
                selected_bytes as f64 / total_bytes as f64,
                tr_format!(
                    // Translators: the device meter, as in "3.2 GB of 64 GB".
                    gettext("{used} of {total}"),
                    used = human_bytes(selected_bytes),
                    total = human_bytes(total_bytes)
                ),
            )
        };

        // Under capacity the meter stacks the selection by genre; over
        // capacity (or with no capacity reading) it falls back to a single
        // accent/error fill spanning `fraction`.
        let segments = if over_capacity || total_bytes == 0 {
            vec![BarSegment {
                fraction,
                tint: SegmentTint::Plain,
                label: None,
            }]
        } else {
            plan.as_ref()
                .map(|plan| genre_segments(plan, total_bytes))
                .unwrap_or_default()
        };
        let bar = occupation_bar(segments, &text, over_capacity);
        self.bottom_bar.meter.append(&bar);

        // --- Actions (extreme right) ---
        let actions = &self.bottom_bar.actions;

        let forget = gtk::Button::with_label(&gettext("Forget device"));
        {
            let panel = self.clone();
            let device_id = device.id.clone();
            forget.connect_clicked(move |_| {
                // The runtime reports the outcome either way; the panel
                // only lets go of a device that was actually forgotten.
                if !panel
                    .command_controller
                    .dispatch_succeeded(ApplicationCommand::ForgetDevice {
                        device_id: device_id.clone(),
                    })
                {
                    return;
                }
                Self::clear(&panel.body);
                panel.bottom_bar.clear();
                // The selection is gone; the summary now reads empty.
                panel.current_device.replace(None);
                panel.current_device_connected.set(false);
                panel.fire_summary_refresh();
                let on_forgotten = panel.on_device_forgotten.borrow().clone();
                if let Some(on_forgotten) = on_forgotten {
                    on_forgotten();
                }
            });
        }
        actions.append(&forget);

        // Analyse the selection's missing BPM/key/waveforms. Only shown
        // when there is something analysable (always zero off Pioneer).
        if readiness.analyzable > 0 {
            let analyse = gtk::Button::with_label(&tr_format!(
                ngettext(
                    "Analyse {count} missing track",
                    "Analyse {count} missing tracks",
                    plural_count(readiness.analyzable)
                ),
                count = readiness.analyzable
            ));
            {
                let panel = self.clone();
                let device_id = device.id.clone();
                analyse.connect_clicked(move |_| {
                    panel.command_controller.dispatch_succeeded(
                        ApplicationCommand::AnalyzeDeviceTracks {
                            device_id: device_id.clone(),
                        },
                    );
                });
            }
            actions.append(&analyse);
        }

        // A sync the engine would refuse, named beside the Sync button it
        // greys out, with what the user can do about it.
        let blocker = plan.as_ref().and_then(|plan| plan.blocker);
        if let Some(blocker) = blocker {
            let reason = gtk::Label::new(Some(&sync_blocker_text(blocker)));
            reason.add_css_class("dim-label");
            reason.set_wrap(true);
            reason.set_max_width_chars(48);
            reason.set_xalign(1.0);
            actions.append(&reason);
        }

        let sync = gtk::Button::with_label(&gettext("Sync"));
        sync.add_css_class("suggested-action");
        sync.set_sensitive(
            connected && !pending && plan.is_some() && !over_capacity && blocker.is_none(),
        );
        {
            let command_controller = self.command_controller.clone();
            let root = self.root.clone();
            let device_id = device.id.clone();
            let remove_count = plan.as_ref().map(|p| p.to_remove.len()).unwrap_or(0);
            let warnings = PreSyncWarnings {
                missing_bpm: readiness.missing_bpm,
                missing_key: readiness.missing_key,
                missing_waveform: readiness.missing_waveform,
                missing_beat_grid: readiness.missing_beat_grid,
                remove_count,
            };
            sync.connect_clicked(move |_| {
                let dispatch = {
                    let command_controller = command_controller.clone();
                    let device_id = device_id.clone();
                    move |remove_stale: bool| {
                        command_controller.dispatch_succeeded(ApplicationCommand::SyncDevice {
                            device_id: device_id.clone(),
                            remove_stale,
                        });
                    }
                };
                // Confirm before a sync that would delete stale tracks
                // (destructive) or leave analysis gaps on Pioneer hardware.
                if warnings.needs_dialog() {
                    match root.root().and_downcast::<gtk::Window>() {
                        Some(parent) => {
                            confirm_sync(&parent, warnings, move || dispatch(true));
                        }
                        // No window to host the dialog (should not happen
                        // while visible): proceed, but keep stale files
                        // rather than deleting without consent.
                        None => dispatch(warnings.remove_count == 0),
                    }
                } else {
                    dispatch(true);
                }
            });
        }
        actions.append(&sync);
    }
}

/// The panel's fixed footer. The occupation meter and the actions are
/// refilled on every selection change; the entire-library tick only when
/// the panel is rebuilt, so ticking it never replaces it under the pointer.
#[derive(Clone)]
struct BottomBar {
    root: gtk::Box,
    meter: gtk::Box,
    entire_library: gtk::Box,
    actions: gtk::Box,
}

impl BottomBar {
    fn new() -> Self {
        let root = gtk::Box::new(gtk::Orientation::Horizontal, 18);
        root.add_css_class("device-sync-bottom-bar");
        let meter = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        meter.set_hexpand(true);
        let entire_library = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        entire_library.set_valign(gtk::Align::Center);
        let actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        root.append(&meter);
        root.append(&entire_library);
        root.append(&actions);
        Self {
            root,
            meter,
            entire_library,
            actions,
        }
    }

    /// Shows `tick`, or no entire-library tick for a format that sends
    /// only playlists.
    fn show_entire_library(&self, tick: Option<gtk::CheckButton>) {
        DeviceSyncPanel::clear(&self.entire_library);
        if let Some(tick) = tick {
            self.entire_library.append(&tick);
        }
    }

    fn clear(&self) {
        DeviceSyncPanel::clear(&self.meter);
        DeviceSyncPanel::clear(&self.entire_library);
        DeviceSyncPanel::clear(&self.actions);
    }
}

/// The device's icon, then its name over where it is mounted.
fn device_identity(device: &ConnectedDevice, name: &str) -> gtk::Box {
    let icon = gtk::Image::from_icon_name(device_kind_icon(device.kind));
    icon.set_pixel_size(DEVICE_ICON_SIZE);
    icon.add_css_class("device-sync-icon");

    let title = gtk::Label::new(Some(name));
    title.add_css_class("device-sync-title");
    title.set_xalign(0.0);
    title.set_ellipsize(gtk::pango::EllipsizeMode::End);
    let mount = gtk::Label::new(Some(&device.target.location_label()));
    mount.add_css_class("dim-label");
    mount.set_xalign(0.0);
    mount.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
    let names = gtk::Box::new(gtk::Orientation::Vertical, 1);
    names.set_valign(gtk::Align::Center);
    names.append(&title);
    names.append(&mount);

    let identity = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    identity.append(&icon);
    identity.append(&names);
    identity
}

/// Let a check list's `scroller` run under the header: its scrollbar
/// starts below it, and `app.css` starts its rows below it.
fn under_header(scroller: gtk::ScrolledWindow) -> gtk::Widget {
    scroller.vscrollbar().set_margin_top(DEVICE_HEADER_HEIGHT);
    scroller.upcast()
}

/// What a check list with no entries says instead, clear of the header
/// floating over it.
fn empty_list(text: &str) -> gtk::Widget {
    let empty = gtk::Label::new(Some(text));
    empty.add_css_class("dim-label");
    empty.add_css_class("device-sync-empty");
    empty.set_xalign(0.0);
    empty.set_valign(gtk::Align::Start);
    empty.set_wrap(true);
    empty.set_margin_top(DEVICE_HEADER_HEIGHT);
    empty.upcast()
}

fn section_label(text: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.add_css_class("device-sync-section");
    label.set_xalign(0.0);
    label
}

/// One metric of the Pioneer export's analysis coverage: its icon and
/// name, a round status badge — a green tick when complete or an amber
/// mark when not — and the matching caption. Pioneer hardware reads BPM,
/// key, waveforms and beat grids from the export, so a gap here is a gap
/// on the player.
fn analysis_status(icon: &str, name: &str, missing: usize) -> gtk::Box {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);

    let metric_icon = gtk::Image::from_icon_name(icon);
    metric_icon.add_css_class("dim-label");
    row.append(&metric_icon);

    let name_label = gtk::Label::new(Some(name));
    name_label.set_xalign(0.0);
    name_label.add_css_class("dim-label");
    row.append(&name_label);

    let (icon, badge_class, text, text_class) = if missing == 0 {
        (
            "object-select-symbolic",
            "ok",
            gettext("Complete"),
            "device-analysis-ok",
        )
    } else {
        (
            "emblem-important-symbolic",
            "warn",
            tr_format!(
                npgettext(
                    "count of tracks",
                    "{count} missing",
                    "{count} missing",
                    plural_count(missing)
                ),
                count = missing
            ),
            "device-analysis-warn",
        )
    };

    let badge = gtk::Image::from_icon_name(icon);
    badge.set_pixel_size(12);
    badge.add_css_class("device-analysis-badge");
    badge.add_css_class(badge_class);
    row.append(&badge);

    let status = gtk::Label::new(Some(&text));
    status.set_xalign(0.0);
    status.add_css_class(text_class);
    row.append(&status);

    row
}

/// The height of the header floating over the check lists. `app.css`
/// starts the lists' first rows this far down (`.device-sync-checklist`),
/// so they rest clear of it until scrolled under it.
const DEVICE_HEADER_HEIGHT: i32 = 112;

/// The size of the device's icon in the header.
const DEVICE_ICON_SIZE: i32 = 48;

const ARTIST_ICON: &str = "avatar-default-symbolic";

/// One coloured run of the occupation bar, as a fraction of the device
/// capacity. The tint is resolved at draw time so the meter tracks the
/// live theme accent and light/dark appearance. `label`, when present,
/// is the hover tooltip naming the slice (e.g. its genre and size).
#[derive(Clone)]
struct BarSegment {
    fraction: f64,
    tint: SegmentTint,
    label: Option<String>,
}

/// How a segment is coloured, resolved against the drawing area's live
/// colour (the theme accent, or the error colour when over capacity) so
/// nothing is baked in and the meter follows the system accent in both
/// light and dark themes.
#[derive(Clone, Copy)]
enum SegmentTint {
    /// The accent (or error colour) verbatim — the single fill shown when
    /// over capacity or when the device capacity is unknown.
    Plain,
    /// The accent rotated this many degrees around the hue wheel, for the
    /// genre palette. `0.0` is the largest genre; each further genre steps
    /// one palette slot.
    AccentHue(f64),
    /// A neutral grey for the aggregated "other genres" tail.
    Muted,
}

/// The genre palette size: the largest 8 genres get distinct accent-
/// derived hues; everything past that aggregates into one grey segment.
const GENRE_PALETTE_CAP: usize = 8;

/// Resolve a [`SegmentTint`] to an opaque `(r, g, b)` against the live
/// `accent` colour. Hues are spread from the accent so the palette
/// honours the user's system accent; the muted tail is a theme-neutral
/// grey ([`crate::chart::MUTED_GREY`]).
fn resolve_tint(tint: SegmentTint, accent: gdk::RGBA) -> (f64, f64, f64) {
    match tint {
        SegmentTint::Plain => (
            accent.red() as f64,
            accent.green() as f64,
            accent.blue() as f64,
        ),
        // The shared categorical palette (also used by the Statistics
        // donuts): the accent rotated around the hue wheel, kept vivid and
        // legible at this meter's translucency.
        SegmentTint::AccentHue(degrees) => crate::chart::categorical_color(accent, degrees),
        SegmentTint::Muted => crate::chart::MUTED_GREY,
    }
}

/// Build the occupation bar's per-genre segments from a sync plan. The
/// largest [`GENRE_PALETTE_CAP`] genres each get an accent-derived hue
/// (largest first); any remainder collapses into one trailing grey
/// "other" segment. Each fraction is the genre's share of the whole
/// device, so the stack spans exactly the `selected / total` width it
/// replaces (the breakdown sums to the plan's `bytes_total`).
fn genre_segments(plan: &SyncPlan, total_bytes: u64) -> Vec<BarSegment> {
    if total_bytes == 0 {
        return Vec::new();
    }
    let hue_step = 360.0 / GENRE_PALETTE_CAP as f64;
    let mut segments = Vec::new();
    let mut other_bytes = 0u64;
    let mut other_count = 0usize;
    for (rank, genre) in plan.genre_bytes.iter().enumerate() {
        if rank < GENRE_PALETTE_CAP {
            let unknown = gettext("Unknown");
            let name = genre.genre.as_deref().unwrap_or(&unknown);
            segments.push(BarSegment {
                fraction: genre.bytes as f64 / total_bytes as f64,
                tint: SegmentTint::AccentHue(rank as f64 * hue_step),
                label: Some(format!("{name} — {}", human_bytes(genre.bytes))),
            });
        } else {
            other_bytes += genre.bytes;
            other_count += 1;
        }
    }
    if other_bytes > 0 {
        segments.push(BarSegment {
            fraction: other_bytes as f64 / total_bytes as f64,
            tint: SegmentTint::Muted,
            label: Some(tr_format!(
                ngettext(
                    "{count} other genre — {size}",
                    "{count} other genres — {size}",
                    plural_count(other_count)
                ),
                count = other_count,
                size = human_bytes(other_bytes)
            )),
        });
    }
    segments
}

/// The disk-occupation meter: a button-height, button-radius pill that
/// paints `segments` left-to-right over a faint trough and centres `text`
/// over them. Trough/fill colours and the rounded clip come from CSS so
/// the meter tracks the theme and matches the adjacent buttons; over
/// capacity it switches to the theme's error colour. Returned as a plain
/// widget so the bottom bar's horizontal box stretches it to the button
/// height.
fn occupation_bar(segments: Vec<BarSegment>, text: &str, over_capacity: bool) -> gtk::Widget {
    let frame = gtk::Overlay::new();
    frame.add_css_class("device-occupation-bar");
    frame.set_hexpand(true);
    // Clip the fill to the CSS border-radius.
    frame.set_overflow(gtk::Overflow::Hidden);

    let fill = gtk::DrawingArea::new();
    fill.add_css_class("device-occupation-fill");
    if over_capacity {
        frame.add_css_class("over-capacity");
        fill.add_css_class("over-capacity");
    }
    // hexpand only: the bar fills the row's height through the default
    // valign=Fill, NOT vexpand — vexpand would propagate up through the
    // Overlay to the bottom bar and make the whole footer claim vertical
    // space, ballooning it (and the buttons) far past the button height.
    fill.set_hexpand(true);
    let draw_segments = segments.clone();
    fill.set_draw_func(move |area, cr, width, height| {
        let w = width as f64;
        let h = height as f64;
        if w <= 0.0 || h <= 0.0 {
            return;
        }
        let accent = area.color();
        let mut x = 0.0;
        for segment in &draw_segments {
            let segment_width = (segment.fraction.clamp(0.0, 1.0) * w).min(w - x);
            if segment_width <= 0.0 {
                continue;
            }
            let (r, g, b) = resolve_tint(segment.tint, accent);
            cr.set_source_rgba(r, g, b, 0.45);
            cr.rectangle(x, 0.0, segment_width, h);
            let _ = cr.fill();
            x += segment_width;
        }
    });
    frame.set_child(Some(&fill));

    let label = gtk::Label::new(Some(text));
    label.add_css_class("device-occupation-label");
    label.set_hexpand(true);
    label.set_halign(gtk::Align::Fill);
    label.set_xalign(0.5);
    label.set_ellipsize(gtk::pango::EllipsizeMode::End);
    label.set_margin_start(10);
    label.set_margin_end(10);
    frame.add_overlay(&label);

    // Name the genre slice under the pointer with a popover whose arrow
    // points at that slice — unlike a plain tooltip (which floats by the
    // cursor with no anchor), it tracks the segment it describes. The fill
    // and label are made input-transparent so the frame is the unambiguous
    // hover target. Only built when some segment carries a label; segments
    // with none (the single over-capacity fill) pop it back down.
    if segments.iter().any(|s| s.label.is_some()) {
        fill.set_can_target(false);
        label.set_can_target(false);

        let tip_label = gtk::Label::new(None);
        tip_label.set_margin_top(4);
        tip_label.set_margin_bottom(4);
        tip_label.set_margin_start(8);
        tip_label.set_margin_end(8);
        let popover = gtk::Popover::new();
        popover.set_autohide(false);
        popover.set_position(gtk::PositionType::Top);
        popover.set_child(Some(&tip_label));
        popover.set_parent(&frame);
        // A popover attached with `set_parent` must be unparented before
        // its parent is finalized, or GTK warns and leaks the surface. The
        // bottom bar rebuilds this frame on every selection change. Guard
        // against a double unparent in case dispose already detached it.
        {
            let popover = popover.clone();
            frame.connect_destroy(move |_| {
                if popover.parent().is_some() {
                    popover.unparent();
                }
            });
        }

        let motion = gtk::EventControllerMotion::new();
        // Index of the slice the popover currently points at, so moving
        // within one slice doesn't re-pop it; `usize::MAX` means hidden.
        let shown = Rc::new(Cell::new(usize::MAX));
        {
            // Weak frame ref: capturing it strongly here would cycle
            // (frame → controller → closure → frame) and leak the bar.
            let frame = frame.downgrade();
            let segments = segments.clone();
            let popover = popover.clone();
            let shown = shown.clone();
            motion.connect_motion(move |_, x, _y| {
                let Some(frame) = frame.upgrade() else {
                    return;
                };
                let w = frame.width() as f64;
                let height = frame.height();
                if w <= 0.0 {
                    return;
                }
                let mut start = 0.0;
                for (index, segment) in segments.iter().enumerate() {
                    let segment_width = (segment.fraction.clamp(0.0, 1.0) * w).min(w - start);
                    if segment_width <= 0.0 {
                        continue;
                    }
                    if x >= start && x < start + segment_width {
                        match &segment.label {
                            Some(text) if shown.replace(index) != index => {
                                tip_label.set_text(text);
                                popover.set_pointing_to(Some(&gdk::Rectangle::new(
                                    start as i32,
                                    0,
                                    segment_width as i32,
                                    height,
                                )));
                                popover.popup();
                            }
                            Some(_) => {}
                            None => {
                                shown.set(usize::MAX);
                                popover.popdown();
                            }
                        }
                        return;
                    }
                    start += segment_width;
                }
                shown.set(usize::MAX);
                popover.popdown();
            });
        }
        {
            let popover = popover.clone();
            motion.connect_leave(move |_| {
                shown.set(usize::MAX);
                popover.popdown();
            });
        }
        frame.add_controller(motion);
    }

    frame.upcast()
}

/// What the user should be told before a sync proceeds. A removal count
/// (stale tracks that would be deleted — destructive) and the Pioneer
/// analysis gaps (BPM/key/waveform/beat grid the hardware will show as
/// missing). Zero across the board means no dialog is needed.
#[derive(Clone, Copy)]
struct PreSyncWarnings {
    missing_bpm: usize,
    missing_key: usize,
    missing_waveform: usize,
    missing_beat_grid: usize,
    remove_count: usize,
}

impl PreSyncWarnings {
    /// Whether any selected track lacks BPM, key, waveform or beat grid.
    fn analysis_incomplete(&self) -> bool {
        self.missing_bpm + self.missing_key + self.missing_waveform + self.missing_beat_grid > 0
    }

    /// Whether the sync warrants a confirmation modal at all.
    fn needs_dialog(&self) -> bool {
        self.remove_count > 0 || self.analysis_incomplete()
    }

    /// The caution sentence about analysis gaps, or `None` when complete.
    fn analysis_sentence(&self) -> Option<String> {
        if !self.analysis_incomplete() {
            return None;
        }
        let mut parts = Vec::new();
        if self.missing_bpm > 0 {
            parts.push(tr_format!(
                gettext("{count} missing BPM"),
                count = self.missing_bpm
            ));
        }
        if self.missing_key > 0 {
            parts.push(tr_format!(
                gettext("{count} missing key"),
                count = self.missing_key
            ));
        }
        if self.missing_waveform > 0 {
            parts.push(tr_format!(
                gettext("{count} missing waveform"),
                count = self.missing_waveform
            ));
        }
        if self.missing_beat_grid > 0 {
            parts.push(tr_format!(
                gettext("{count} missing beat grid"),
                count = self.missing_beat_grid
            ));
        }
        Some(tr_format!(
            gettext(
                "Some selected tracks are not fully analysed ({gaps}). They will still sync, \
                 but that information will be missing on Pioneer players. Run Analyse first \
                 to fill the gaps."
            ),
            gaps = phrase_list(&parts)
        ))
    }

    /// The destructive sentence about stale removals, or `None`.
    fn removal_sentence(&self) -> Option<String> {
        if self.remove_count == 0 {
            return None;
        }
        Some(tr_format!(
            ngettext(
                "Syncing will remove {count} track from this device that is no longer in your selected playlists.",
                "Syncing will remove {count} tracks from this device that are no longer in your selected playlists.",
                plural_count(self.remove_count)
            ),
            count = self.remove_count
        ))
    }
}

/// Confirm a sync that has something the user should weigh first: stale
/// removals (destructive) and/or Pioneer analysis gaps (a caution).
/// `on_confirm` fires only on the proceed button.
fn confirm_sync(parent: &gtk::Window, warnings: PreSyncWarnings, on_confirm: impl Fn() + 'static) {
    // Analysis caution first (informational), then the removal warning
    // (destructive) closest to the action button.
    let detail = [warnings.analysis_sentence(), warnings.removal_sentence()]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join("\n\n");
    // Removals delete files, so keep the stronger wording; an analysis-only
    // caution is a plain "proceed anyway".
    let confirm_label = if warnings.remove_count > 0 {
        gettext("Sync and remove")
    } else {
        gettext("Sync anyway")
    };

    crate::confirmation::show_confirmation_alert(
        parent,
        &gettext("Sync device"),
        &detail,
        &confirm_label,
        on_confirm,
    );
}

/// Format a byte count in SI units (powers of 1000), matching how the
/// desktop reports disk sizes so "14.9 GB" lines up with the file
/// manager.
fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1000.0 && unit < UNITS.len() - 1 {
        value /= 1000.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// The listed artists a saved selection ticks. The list shows each artist
/// under one spelling; a selection saved under another spelling of the
/// name ("DAFT PUNK" for "Daft Punk") ticks that entry.
fn ticked_artists(listed: &[String], saved: &[String]) -> std::collections::HashSet<String> {
    let saved: std::collections::HashSet<CollationKey> = saved
        .iter()
        .map(|artist| CollationKey::new(artist))
        .collect();
    listed
        .iter()
        .filter(|artist| saved.contains(&CollationKey::new(artist)))
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::ticked_artists;

    #[test]
    fn a_saved_artist_ticks_its_entry_whatever_spelling_it_was_saved_with() {
        let listed = ["Air", "Daft Punk", "Zero 7"].map(str::to_owned);
        let saved = ["DAFT PUNK", "air", "Gone From The Library"].map(str::to_owned);

        assert_eq!(
            ticked_artists(&listed, &saved),
            HashSet::from(["Air".to_owned(), "Daft Punk".to_owned()])
        );
    }
}
