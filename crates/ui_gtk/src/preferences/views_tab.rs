// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

use std::cell::Cell;
use std::rc::Rc;

use gtk::glib;
use gtk::prelude::*;
use sustain_app_runtime::{Appearance, UserSettings};
use sustain_i18n::gettext;

use super::super::{
    ApplicationCommand, appearance::apply_appearance, command_controller::SharedCommandController,
};
use super::ViewSettingsChangedCallback;
use super::switch_row::{build_helper_label, build_switch_row, connect_setting_switch};

pub(super) fn build(
    command_controller: SharedCommandController,
    view_settings_changed: ViewSettingsChangedCallback,
) -> gtk::Widget {
    let content = gtk::Box::new(gtk::Orientation::Vertical, 18);
    content.set_margin_top(24);
    content.set_margin_end(24);
    content.set_margin_bottom(24);
    content.set_margin_start(24);

    let initial = command_controller.runtime().borrow().settings().ui.clone();

    content.append(&build_appearance_row(
        command_controller.clone(),
        initial.appearance,
    ));

    let artists_row = build_switch_row(
        &gettext("Show Artists in the sidebar"),
        &gettext("Lists the Artists view in the left column's Library section."),
        initial.sidebar_show_artists,
    );
    wire_view_switch(
        &artists_row.switch,
        command_controller.clone(),
        view_settings_changed.clone(),
        ViewFlag::SidebarArtists,
    );
    content.append(&artists_row.container);

    let duplicates_row = build_switch_row(
        &gettext("Show Duplicates in the sidebar"),
        &gettext("Lists the Duplicates view in the left column's Library section."),
        initial.sidebar_show_duplicates,
    );
    wire_view_switch(
        &duplicates_row.switch,
        command_controller.clone(),
        view_settings_changed.clone(),
        ViewFlag::SidebarDuplicates,
    );
    content.append(&duplicates_row.container);

    let statistics_row = build_switch_row(
        &gettext("Show Statistics in the sidebar"),
        &gettext("Lists the Statistics view in the left column's Library section."),
        initial.sidebar_show_statistics,
    );
    wire_view_switch(
        &statistics_row.switch,
        command_controller.clone(),
        view_settings_changed.clone(),
        ViewFlag::SidebarStatistics,
    );
    content.append(&statistics_row.container);

    let history_row = build_switch_row(
        &gettext("Show History in the sidebar"),
        &gettext("Lists the History view in the left column's Library section."),
        initial.sidebar_show_history,
    );
    wire_view_switch(
        &history_row.switch,
        command_controller.clone(),
        view_settings_changed.clone(),
        ViewFlag::SidebarHistory,
    );
    content.append(&history_row.container);

    let counts_row = build_switch_row(
        &gettext("Show counts in the sidebar"),
        &gettext("Shows how many songs Music and each playlist hold, at the right of their rows."),
        initial.sidebar_show_counts,
    );
    wire_view_switch(
        &counts_row.switch,
        command_controller.clone(),
        view_settings_changed.clone(),
        ViewFlag::SidebarCounts,
    );
    content.append(&counts_row.container);

    let waveform_row = build_switch_row(
        &gettext("Show the waveform in Now Playing"),
        &gettext(
            "Draws the playing track's waveform in place of the progress bar, \
         once audio analysis has measured it.",
        ),
        initial.now_playing_waveform,
    );
    wire_view_switch(
        &waveform_row.switch,
        command_controller,
        view_settings_changed,
        ViewFlag::NowPlayingWaveform,
    );
    content.append(&waveform_row.container);

    content.upcast()
}

/// The Appearance row: Follow System, Light or Dark, side by side in a
/// linked group, the held one pressed.
fn build_appearance_row(
    command_controller: SharedCommandController,
    initial: Appearance,
) -> gtk::Widget {
    let container = gtk::Box::new(gtk::Orientation::Vertical, 4);
    container.add_css_class("preference-switch-row");
    let header = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let label = gtk::Label::new(Some(&gettext("Appearance")));
    label.set_xalign(0.0);
    label.set_hexpand(true);
    header.append(&label);

    let choices = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    choices.add_css_class("linked");
    choices.set_valign(gtk::Align::Center);
    let buttons: Vec<(Appearance, gtk::ToggleButton)> = [
        (Appearance::FollowSystem, gettext("Follow System")),
        (Appearance::Light, gettext("Light")),
        (Appearance::Dark, gettext("Dark")),
    ]
    .into_iter()
    .map(|(appearance, text)| (appearance, gtk::ToggleButton::with_label(&text)))
    .collect();
    for (appearance, button) in &buttons {
        if let Some((_, first)) = buttons.first().filter(|(_, first)| first != button) {
            button.set_group(Some(first));
        }
        button.set_active(*appearance == initial);
        choices.append(button);
    }
    header.append(&choices);
    container.append(&header);
    container.append(&build_helper_label(&gettext(
        "Follow System draws Sustain light or dark as the desktop's style asks.",
    )));

    let weak_buttons: Rc<[(Appearance, glib::WeakRef<gtk::ToggleButton>)]> = buttons
        .iter()
        .map(|(appearance, button)| (*appearance, button.downgrade()))
        .collect();
    // Set while a refused change presses the held choice again, which
    // toggles the buttons without a new request.
    let syncing = Rc::new(Cell::new(false));
    for (appearance, button) in buttons {
        let command_controller = command_controller.clone();
        let weak_buttons = weak_buttons.clone();
        let syncing = syncing.clone();
        button.connect_toggled(move |button| {
            if !button.is_active() || syncing.get() {
                return;
            }
            let mut settings = command_controller.runtime().borrow().settings().clone();
            if settings.ui.appearance == appearance {
                return;
            }
            settings.ui.appearance = appearance;
            // A refusal is reported once by `UiCommandController`.
            let _result = command_controller.dispatch(ApplicationCommand::UpdateSettings(settings));
            let held = command_controller
                .runtime()
                .borrow()
                .settings()
                .ui
                .appearance;
            apply_appearance(held);
            if held != appearance {
                let held_button = weak_buttons
                    .iter()
                    .find(|(choice, _)| *choice == held)
                    .and_then(|(_, button)| button.upgrade());
                if let Some(held_button) = held_button {
                    syncing.set(true);
                    held_button.set_active(true);
                    syncing.set(false);
                }
            }
        });
    }

    container.upcast()
}

#[derive(Clone, Copy)]
enum ViewFlag {
    SidebarArtists,
    SidebarDuplicates,
    SidebarStatistics,
    SidebarHistory,
    SidebarCounts,
    NowPlayingWaveform,
}

impl ViewFlag {
    fn of(self, settings: &mut UserSettings) -> &mut bool {
        match self {
            Self::SidebarArtists => &mut settings.ui.sidebar_show_artists,
            Self::SidebarDuplicates => &mut settings.ui.sidebar_show_duplicates,
            Self::SidebarStatistics => &mut settings.ui.sidebar_show_statistics,
            Self::SidebarHistory => &mut settings.ui.sidebar_show_history,
            Self::SidebarCounts => &mut settings.ui.sidebar_show_counts,
            Self::NowPlayingWaveform => &mut settings.ui.now_playing_waveform,
        }
    }
}

fn wire_view_switch(
    switch: &gtk::Switch,
    command_controller: SharedCommandController,
    view_settings_changed: ViewSettingsChangedCallback,
    flag: ViewFlag,
) {
    let command_controller_for_apply = command_controller.clone();
    let held = Rc::new(move || {
        let mut held = command_controller.runtime().borrow().settings().clone();
        *flag.of(&mut held)
    });
    let held_for_apply = held.clone();
    connect_setting_switch(
        switch,
        move |requested_state| {
            let mut settings = command_controller_for_apply
                .runtime()
                .borrow()
                .settings()
                .clone();
            *flag.of(&mut settings) = requested_state;
            // A refusal is reported once by `UiCommandController`.
            let _result =
                command_controller_for_apply.dispatch(ApplicationCommand::UpdateSettings(settings));
            if held_for_apply() == requested_state {
                // Apply the change to the live UI (sidebar rows now, the
                // Now Playing waveform) without a relaunch.
                view_settings_changed();
            }
        },
        move || held(),
    );
}
