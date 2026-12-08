// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! View As (#464): how a pane shows its set of tracks, as a list or as
//! albums. Music, the whole library, is the pane that offers it; each such
//! pane remembers its own choice.
//!
//! One stateful action, `app.view-as`, holds the shown pane's choice. Its
//! switch on the status bar and its items in the main menu
//! ([`menu_section`]) are radios on the action, so they follow it on their
//! own. Where the page shown offers no View As, the action is disabled,
//! which hides both ([`ViewAsChoice::follow_page`]).
//!
//! The sidebar selection still decides which page is shown: a change of
//! choice announces the selection again, and the page for Music is the one
//! its choice names ([`ViewAsChoice::music_page`]).

use std::cell::{Cell, OnceCell};
use std::rc::Rc;

use gtk::prelude::*;
use gtk::{gio, glib};
use sustain_app_runtime::ViewAs;
use sustain_i18n::gettext;

use crate::sidebar::PlaylistSidebar;
use crate::{ALBUMS_VIEW, SONGS_VIEW};

/// The action holding the shown pane's choice, its state the choice's
/// [`target`].
pub(crate) const VIEW_AS_ACTION: &str = "view-as";

/// Every choice, in the order the switch and the menu offer them.
const CHOICES: [ViewAs; 2] = [ViewAs::List, ViewAs::Albums];

/// The action target naming `view_as`.
pub(crate) fn target(view_as: ViewAs) -> &'static str {
    match view_as {
        ViewAs::List => "list",
        ViewAs::Albums => "albums",
    }
}

fn from_target(target: &str) -> Option<ViewAs> {
    CHOICES
        .into_iter()
        .find(|view_as| self::target(*view_as) == target)
}

/// The choice's label on the switch.
fn label(view_as: ViewAs) -> String {
    match view_as {
        ViewAs::List => gettext("List"),
        ViewAs::Albums => gettext("Albums"),
    }
}

/// The choice's item in the main menu, and its button's tooltip.
fn menu_label(view_as: ViewAs) -> String {
    match view_as {
        ViewAs::List => gettext("View as list"),
        ViewAs::Albums => gettext("View as albums"),
    }
}

/// The main menu's View As items, hidden where the shown pane offers none.
pub(crate) fn menu_section() -> gio::Menu {
    let section = gio::Menu::new();
    for view_as in CHOICES {
        let item = gio::MenuItem::new(Some(&menu_label(view_as)), None);
        item.set_action_and_target_value(
            Some(&format!("app.{VIEW_AS_ACTION}")),
            Some(&target(view_as).to_variant()),
        );
        item.set_attribute_value("hidden-when", Some(&"action-disabled".to_variant()));
        section.append_item(&item);
    }
    section
}

#[derive(Clone)]
pub(crate) struct ViewAsChoice {
    inner: Rc<ViewAsChoiceInner>,
}

struct ViewAsChoiceInner {
    action: gio::SimpleAction,
    /// Music's choice.
    music: Cell<ViewAs>,
    switch: gtk::Box,
    /// Announces the sidebar selection again, so the page shown follows a
    /// new choice.
    on_change: OnceCell<Rc<dyn Fn()>>,
}

impl ViewAsChoice {
    /// Installs `app.view-as`, with `music` as Music's choice.
    pub(crate) fn new(app: &gtk::Application, music: ViewAs) -> Self {
        let action = gio::SimpleAction::new_stateful(
            VIEW_AS_ACTION,
            Some(glib::VariantTy::STRING),
            &target(music).to_variant(),
        );
        app.add_action(&action);

        let switch = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        switch.add_css_class("view-as-switch");
        switch.set_valign(gtk::Align::Center);
        switch.update_property(&[gtk::accessible::Property::Label(&gettext("View as"))]);
        for view_as in CHOICES {
            let button = gtk::ToggleButton::with_label(&label(view_as));
            button.set_action_name(Some(&format!("app.{VIEW_AS_ACTION}")));
            button.set_action_target_value(Some(&target(view_as).to_variant()));
            button.set_tooltip_text(Some(&menu_label(view_as)));
            switch.append(&button);
        }
        action
            .bind_property("enabled", &switch, "visible")
            .sync_create()
            .build();

        let choice = Self {
            inner: Rc::new(ViewAsChoiceInner {
                action,
                music: Cell::new(music),
                switch,
                on_change: OnceCell::new(),
            }),
        };
        let weak = Rc::downgrade(&choice.inner);
        choice
            .inner
            .action
            .connect_change_state(move |action, value| {
                let Some(inner) = weak.upgrade() else {
                    return;
                };
                let Some(view_as) = value.and_then(|value| value.str()).and_then(from_target)
                else {
                    return;
                };
                if view_as == inner.music.get() {
                    return;
                }
                action.set_state(&target(view_as).to_variant());
                inner.music.set(view_as);
                if let Some(on_change) = inner.on_change.get() {
                    on_change();
                }
            });
        choice
    }

    /// The switch, for the status bar.
    pub(crate) fn switch(&self) -> &gtk::Box {
        &self.inner.switch
    }

    /// Calls `on_change` on each new choice, to announce the sidebar
    /// selection again. Call once.
    pub(crate) fn connect_changed(&self, on_change: impl Fn() + 'static) {
        let first = self.inner.on_change.set(Rc::new(on_change)).is_ok();
        assert!(first, "View As announces its changes to one listener");
    }

    /// Music's choice.
    pub(crate) fn music(&self) -> ViewAs {
        self.inner.music.get()
    }

    /// Shows Music as `view_as`, which becomes its choice.
    pub(crate) fn show_music(&self, view_as: ViewAs, sidebar: &PlaylistSidebar) {
        self.inner.music.set(view_as);
        // Selecting Music announces it, shown as its new choice.
        sidebar.select_music();
    }

    /// The page showing Music as its choice says.
    pub(crate) fn music_page(&self) -> &'static str {
        page(self.music())
    }

    /// Offers View As while `page`, the content stack's shown page, is
    /// Music's. Duplicates, History and devices show their pages without
    /// a change of the sidebar selection, so the page, not the selection,
    /// says whether it is offered.
    pub(crate) fn follow_page(&self, page: Option<&str>) {
        let offered = CHOICES
            .into_iter()
            .any(|view_as| Some(self::page(view_as)) == page);
        if offered {
            self.inner
                .action
                .set_state(&target(self.music()).to_variant());
        }
        self.inner.action.set_enabled(offered);
    }
}

/// The page showing the library as `view_as`.
fn page(view_as: ViewAs) -> &'static str {
    match view_as {
        ViewAs::List => SONGS_VIEW,
        ViewAs::Albums => ALBUMS_VIEW,
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    fn app() -> gtk::Application {
        gtk::Application::builder()
            .application_id("io.github.open_sustain.sustain.ViewAsTest")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build()
    }

    #[test]
    fn a_new_choice_is_music_s_and_announced_once() {
        crate::test_support::with_gtk(|| {
            let app = app();
            let choice = ViewAsChoice::new(&app, ViewAs::List);
            let announced = Rc::new(RefCell::new(0));
            {
                let announced = announced.clone();
                choice.connect_changed(move || *announced.borrow_mut() += 1);
            }
            choice.follow_page(Some(SONGS_VIEW));
            assert_eq!(choice.music_page(), SONGS_VIEW);

            choice
                .inner
                .action
                .change_state(&target(ViewAs::Albums).to_variant());
            assert_eq!(choice.music(), ViewAs::Albums);
            assert_eq!(choice.music_page(), ALBUMS_VIEW);
            assert_eq!(*announced.borrow(), 1);

            // Choosing what is already chosen announces nothing.
            choice
                .inner
                .action
                .change_state(&target(ViewAs::Albums).to_variant());
            assert_eq!(*announced.borrow(), 1);
        });
    }

    #[test]
    fn view_as_is_offered_on_music_alone() {
        crate::test_support::with_gtk(|| {
            let app = app();
            let choice = ViewAsChoice::new(&app, ViewAs::Albums);

            choice.follow_page(Some(crate::DUPLICATES_VIEW));
            assert!(!choice.inner.action.is_enabled());
            assert!(!choice.switch().is_visible());

            choice.follow_page(Some(ALBUMS_VIEW));
            assert!(choice.inner.action.is_enabled());
            assert!(choice.switch().is_visible());
            assert_eq!(
                choice
                    .inner
                    .action
                    .state()
                    .and_then(|state| state.get::<String>()),
                Some(target(ViewAs::Albums).to_owned())
            );
        });
    }
}
