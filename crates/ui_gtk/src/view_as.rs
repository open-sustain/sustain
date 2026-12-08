// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! View As (#464): how a pane shows its set of tracks, as a list, as
//! albums or as a carousel. Music, the whole library; Artists, the
//! selected artist's tracks; and the playlists, one pane for every
//! playlist, smart playlist and folder, offer it; each remembers its own choice ([`ViewAsPane`]).
//!
//! One stateful action, `app.view-as`, holds the shown pane's choice. Its
//! switch on the status bar and its items in the main menu
//! ([`menu_section`]) are radios on the action, so they follow it on their
//! own. Where the page shown offers no View As, the action is disabled,
//! which hides both ([`ViewAsChoice::follow_page`]).
//!
//! A new choice goes to the window, which shows the pane as it says
//! ([`ViewAsChoice::connect_changed`]): Music's choice names its page
//! ([`ViewAsChoice::music_page`]), its carousel its list's page
//! with the strip shown; Artists' and the playlists' what their page shows below
//! its header.

use std::cell::{Cell, OnceCell};
use std::rc::Rc;

use gtk::prelude::*;
use gtk::{gio, glib};
use sustain_app_runtime::ViewAs;
use sustain_i18n::gettext;

use crate::sidebar::PlaylistSidebar;
use crate::{ALBUMS_VIEW, ARTISTS_VIEW, PLAYLISTS_VIEW, SONGS_VIEW};

/// The action holding the shown pane's choice, its state the choice's
/// [`target`].
pub(crate) const VIEW_AS_ACTION: &str = "view-as";

/// Every choice, in the order the switch and the menu offer them.
const CHOICES: [ViewAs; 3] = [ViewAs::List, ViewAs::Albums, ViewAs::Carousel];

/// The action target naming `view_as`.
pub(crate) fn target(view_as: ViewAs) -> &'static str {
    match view_as {
        ViewAs::List => "list",
        ViewAs::Albums => "albums",
        ViewAs::Carousel => "carousel",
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
        ViewAs::Carousel => gettext("Carousel"),
    }
}

/// The choice's item in the main menu, and its button's tooltip.
fn menu_label(view_as: ViewAs) -> String {
    match view_as {
        ViewAs::List => gettext("View as list"),
        ViewAs::Albums => gettext("View as albums"),
        ViewAs::Carousel => gettext("View as carousel"),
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

/// A pane offering View As, remembering its own choice.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ViewAsPane {
    /// The whole library, its list and its albums each a page.
    Music,
    /// The selected artist's tracks, on the Artists page.
    Artists,
    /// Every playlist, smart playlist and folder, on the playlists page.
    Playlists,
}

impl ViewAsPane {
    /// The pane `page`, the content stack's page, shows, if it offers View
    /// As.
    fn showing(page: Option<&str>) -> Option<Self> {
        match page? {
            SONGS_VIEW | ALBUMS_VIEW => Some(Self::Music),
            ARTISTS_VIEW => Some(Self::Artists),
            PLAYLISTS_VIEW => Some(Self::Playlists),
            _ => None,
        }
    }
}

/// Called with the pane whose choice changed, and its new choice.
type ChangedCallback = Rc<dyn Fn(ViewAsPane, ViewAs)>;

#[derive(Clone)]
pub(crate) struct ViewAsChoice {
    inner: Rc<ViewAsChoiceInner>,
}

struct ViewAsChoiceInner {
    action: gio::SimpleAction,
    music: Cell<ViewAs>,
    artists: Cell<ViewAs>,
    playlists: Cell<ViewAs>,
    /// The pane the page shown shows, if it offers View As.
    shown: Cell<Option<ViewAsPane>>,
    switch: gtk::Box,
    on_change: OnceCell<ChangedCallback>,
}

impl ViewAsChoiceInner {
    fn choice(&self, pane: ViewAsPane) -> &Cell<ViewAs> {
        match pane {
            ViewAsPane::Music => &self.music,
            ViewAsPane::Artists => &self.artists,
            ViewAsPane::Playlists => &self.playlists,
        }
    }

    /// Makes `view_as` `pane`'s choice, announcing it if new. Returns
    /// whether it was.
    fn choose(&self, pane: ViewAsPane, view_as: ViewAs) -> bool {
        if self.choice(pane).replace(view_as) == view_as {
            return false;
        }
        if self.shown.get() == Some(pane) {
            self.action.set_state(&target(view_as).to_variant());
        }
        if let Some(on_change) = self.on_change.get() {
            on_change(pane, view_as);
        }
        true
    }
}

impl ViewAsChoice {
    /// Installs `app.view-as`, with `music` as Music's choice, `artists`
    /// Artists' and `playlists` the playlists'. Nothing is offered until
    /// [`Self::follow_page`] names a page that does.
    pub(crate) fn new(
        app: &gtk::Application,
        music: ViewAs,
        artists: ViewAs,
        playlists: ViewAs,
    ) -> Self {
        let action = gio::SimpleAction::new_stateful(
            VIEW_AS_ACTION,
            Some(glib::VariantTy::STRING),
            &target(music).to_variant(),
        );
        action.set_enabled(false);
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
                artists: Cell::new(artists),
                playlists: Cell::new(playlists),
                shown: Cell::new(None),
                switch,
                on_change: OnceCell::new(),
            }),
        };
        let weak = Rc::downgrade(&choice.inner);
        choice
            .inner
            .action
            .connect_change_state(move |_action, value| {
                let Some(inner) = weak.upgrade() else {
                    return;
                };
                let Some(pane) = inner.shown.get() else {
                    return;
                };
                let Some(view_as) = value.and_then(|value| value.str()).and_then(from_target)
                else {
                    return;
                };
                inner.choose(pane, view_as);
            });
        choice
    }

    /// The switch, for the status bar.
    pub(crate) fn switch(&self) -> &gtk::Box {
        &self.inner.switch
    }

    /// Calls `on_change` with the pane and its new choice on each new
    /// choice, for the window to show the pane as it says: Music's shows
    /// Music. Call once.
    pub(crate) fn connect_changed(&self, on_change: impl Fn(ViewAsPane, ViewAs) + 'static) {
        let first = self.inner.on_change.set(Rc::new(on_change)).is_ok();
        assert!(first, "View As announces its changes to one listener");
    }

    /// `pane`'s choice.
    pub(crate) fn choice(&self, pane: ViewAsPane) -> ViewAs {
        self.inner.choice(pane).get()
    }

    /// Shows Music as `view_as`, which becomes its choice. A new choice
    /// is announced, which shows Music; the same one is shown here.
    pub(crate) fn show_music(&self, view_as: ViewAs, sidebar: &PlaylistSidebar) {
        if !self.inner.choose(ViewAsPane::Music, view_as) {
            sidebar.select_music();
        }
    }

    /// The page showing Music as its choice says: Carousel is the list's
    /// page, its strip shown.
    pub(crate) fn music_page(&self) -> &'static str {
        match self.choice(ViewAsPane::Music) {
            ViewAs::List | ViewAs::Carousel => SONGS_VIEW,
            ViewAs::Albums => ALBUMS_VIEW,
        }
    }

    /// Offers the choice of the pane `page`, the content stack's shown
    /// page, shows, if it offers View As. Duplicates, History and devices
    /// show their pages without a change of the sidebar selection, so the
    /// page, not the selection, says which pane is shown.
    pub(crate) fn follow_page(&self, page: Option<&str>) {
        let shown = ViewAsPane::showing(page);
        self.inner.shown.set(shown);
        if let Some(pane) = shown {
            self.inner
                .action
                .set_state(&target(self.choice(pane)).to_variant());
        }
        self.inner.action.set_enabled(shown.is_some());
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

    fn choose(choice: &ViewAsChoice, view_as: ViewAs) {
        choice
            .inner
            .action
            .change_state(&target(view_as).to_variant());
    }

    #[test]
    fn a_new_choice_is_the_shown_pane_s_and_announced_once() {
        crate::test_support::with_gtk(|| {
            let app = app();
            let choice = ViewAsChoice::new(&app, ViewAs::List, ViewAs::Albums, ViewAs::List);
            let announced = Rc::new(RefCell::new(Vec::new()));
            {
                let announced = announced.clone();
                choice.connect_changed(move |pane, view_as| {
                    announced.borrow_mut().push((pane, view_as));
                });
            }
            choice.follow_page(Some(SONGS_VIEW));
            assert_eq!(choice.music_page(), SONGS_VIEW);

            choose(&choice, ViewAs::Albums);
            assert_eq!(choice.choice(ViewAsPane::Music), ViewAs::Albums);
            assert_eq!(choice.choice(ViewAsPane::Playlists), ViewAs::List);
            assert_eq!(choice.choice(ViewAsPane::Artists), ViewAs::Albums);
            assert_eq!(choice.music_page(), ALBUMS_VIEW);
            // Choosing what is already chosen announces nothing.
            choose(&choice, ViewAs::Albums);
            assert_eq!(*announced.borrow(), [(ViewAsPane::Music, ViewAs::Albums)]);
            // A carousel stands over the list's page.
            choose(&choice, ViewAs::Carousel);
            assert_eq!(choice.choice(ViewAsPane::Music), ViewAs::Carousel);
            assert_eq!(choice.music_page(), SONGS_VIEW);

            choice.follow_page(Some(PLAYLISTS_VIEW));
            choose(&choice, ViewAs::Albums);
            assert_eq!(choice.choice(ViewAsPane::Playlists), ViewAs::Albums);
            assert_eq!(
                announced.borrow().last(),
                Some(&(ViewAsPane::Playlists, ViewAs::Albums))
            );

            choice.follow_page(Some(ARTISTS_VIEW));
            choose(&choice, ViewAs::List);
            assert_eq!(choice.choice(ViewAsPane::Artists), ViewAs::List);
            assert_eq!(
                announced.borrow().last(),
                Some(&(ViewAsPane::Artists, ViewAs::List))
            );
        });
    }

    #[test]
    fn each_pane_shows_its_own_choice_and_others_none() {
        crate::test_support::with_gtk(|| {
            let app = app();
            let choice = ViewAsChoice::new(&app, ViewAs::Albums, ViewAs::Albums, ViewAs::List);
            let shown_choice = || {
                choice
                    .inner
                    .action
                    .state()
                    .and_then(|state| state.get::<String>())
            };

            choice.follow_page(Some(crate::DUPLICATES_VIEW));
            assert!(!choice.inner.action.is_enabled());
            assert!(!choice.switch().is_visible());

            choice.follow_page(Some(ALBUMS_VIEW));
            assert!(choice.inner.action.is_enabled());
            assert!(choice.switch().is_visible());
            assert_eq!(shown_choice(), Some(target(ViewAs::Albums).to_owned()));

            choice.follow_page(Some(PLAYLISTS_VIEW));
            assert_eq!(shown_choice(), Some(target(ViewAs::List).to_owned()));

            choice.follow_page(Some(ARTISTS_VIEW));
            assert_eq!(shown_choice(), Some(target(ViewAs::Albums).to_owned()));
        });
    }
}
