// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! The mini player (#466): a small window that stands in for the main
//! window, showing the now-playing tile with the transport controls.
//!
//! It borrows the very widgets the top bar shows rather than copies of
//! them, so playback state, the tile's refresh and the controls' handlers
//! stay single. Opening it lends them to its window and hides the main
//! one; whatever shows the main window again (the expand button, a
//! double-click, the menu, the desktop raising Sustain) takes them back
//! and hides the mini player.

use std::{
    cell::OnceCell,
    rc::{Rc, Weak},
};

use gtk::glib;
use gtk::prelude::*;
use sustain_i18n::gettext;

use super::{
    MINI_PLAYER_HEIGHT, MINI_PLAYER_WIDTH, now_playing::NowPlayingView, titlebar::Titlebar,
};

#[derive(Clone)]
pub(crate) struct MiniPlayer(Rc<Inner>);

struct Inner {
    main_window: glib::WeakRef<gtk::ApplicationWindow>,
    titlebar: Titlebar,
    now_playing: NowPlayingView,
    /// Built the first time the mini player opens.
    window: OnceCell<MiniWindow>,
}

struct MiniWindow {
    window: gtk::Window,
    /// Holds the borrowed tile, under the expand button.
    content: gtk::Overlay,
}

impl MiniPlayer {
    pub(crate) fn new(
        main_window: &gtk::ApplicationWindow,
        titlebar: Titlebar,
        now_playing: NowPlayingView,
    ) -> Self {
        let player = Self(Rc::new(Inner {
            main_window: main_window.downgrade(),
            titlebar,
            now_playing,
            window: OnceCell::new(),
        }));
        let inner = Rc::downgrade(&player.0);
        main_window.connect_visible_notify(move |main_window| {
            if main_window.is_visible()
                && let Some(inner) = inner.upgrade()
            {
                Self(inner).take_back();
            }
        });
        // The mini player lives and dies with the window it stands in for.
        // The application drops a destroyed window at once, whoever still
        // holds a reference to it; GTK runs its `destroy` handlers only when
        // the last reference goes.
        if let Some(app) = main_window.application() {
            let inner = Rc::downgrade(&player.0);
            let main = main_window.downgrade();
            app.connect_window_removed(move |_, removed| {
                if main
                    .upgrade()
                    .is_some_and(|main| removed == main.upcast_ref::<gtk::Window>())
                    && let Some(inner) = inner.upgrade()
                    && let Some(mini) = inner.window.get()
                {
                    mini.window.destroy();
                }
            });
        }
        player
    }

    /// Open the mini player in place of the main window, or the main
    /// window in place of the mini player.
    pub(crate) fn toggle(&self) {
        if self.is_open() {
            restore_main_window(&self.0);
        } else {
            self.open();
        }
    }

    fn is_open(&self) -> bool {
        self.0
            .window
            .get()
            .is_some_and(|mini| mini.content.child().is_some())
    }

    fn open(&self) {
        let Some(main_window) = self.0.main_window.upgrade() else {
            return;
        };
        let mini = self
            .0
            .window
            .get_or_init(|| build_window(&main_window, Rc::downgrade(&self.0)));
        let transport = self.0.titlebar.lend_transport();
        let tile = self.0.now_playing.lend_to_mini_player(&transport);
        mini.content.set_child(Some(&tile));
        mini.window.present();
        main_window.set_visible(false);
    }

    /// Give the borrowed widgets back to the main window, now shown again.
    fn take_back(&self) {
        let Some(mini) = self.0.window.get() else {
            return;
        };
        if mini.content.child().is_none() {
            return;
        }
        mini.content.set_child(None::<&gtk::Widget>);
        self.0.now_playing.return_from_mini_player();
        self.0.titlebar.return_transport();
        mini.window.set_visible(false);
    }
}

/// Show the main window; its visibility handler takes the tile back.
fn restore_main_window(inner: &Inner) {
    if let Some(main_window) = inner.main_window.upgrade() {
        main_window.present();
    }
}

fn build_window(main_window: &gtk::ApplicationWindow, inner: Weak<Inner>) -> MiniWindow {
    let window = gtk::Window::builder()
        .title("Sustain")
        .resizable(false)
        .default_width(MINI_PLAYER_WIDTH)
        .default_height(MINI_PLAYER_HEIGHT)
        .build();
    window.set_application(main_window.application().as_ref());
    window.add_css_class("mini-player");
    // An empty titlebar, hidden, keeps GTK's frame around the window, as
    // the main window's does (#404): the desktop's shadow and rounded
    // corners, without a title bar.
    let no_titlebar = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    no_titlebar.set_visible(false);
    window.set_titlebar(Some(&no_titlebar));

    let content = gtk::Overlay::new();
    // The icon takes the tile's own icon shade, as shuffle and repeat do.
    let expand_icon = gtk::Image::from_icon_name("view-fullscreen-symbolic");
    expand_icon.add_css_class("now-playing-side-icon");
    let expand = gtk::Button::new();
    expand.set_child(Some(&expand_icon));
    expand.add_css_class("flat");
    expand.add_css_class("circular");
    expand.add_css_class("mini-player-expand");
    expand.set_tooltip_text(Some(&gettext("Show the full window")));
    expand.set_halign(gtk::Align::End);
    expand.set_valign(gtk::Align::Start);
    let inner_for_expand = inner.clone();
    expand.connect_clicked(move |_| {
        if let Some(inner) = inner_for_expand.upgrade() {
            restore_main_window(&inner);
        }
    });
    content.add_overlay(&expand);

    // A double-click anywhere the controls leave free restores the main
    // window. Claiming it keeps the window handle from maximizing.
    let double_click = gtk::GestureClick::new();
    double_click.connect_pressed(move |gesture, presses, _, _| {
        if presses == 2
            && let Some(inner) = inner.upgrade()
        {
            gesture.set_state(gtk::EventSequenceState::Claimed);
            restore_main_window(&inner);
        }
    });
    content.add_controller(double_click);

    let handle = gtk::WindowHandle::new();
    handle.set_child(Some(&content));
    window.set_child(Some(&handle));

    // Closing it closes Sustain, as closing the main window does: the main
    // window saves what it saves on close, and its end takes this one.
    let main_for_close = main_window.downgrade();
    window.connect_close_request(move |_| {
        if let Some(main_window) = main_for_close.upgrade() {
            main_window.close();
        }
        glib::Propagation::Stop
    });

    MiniWindow { window, content }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gtk::gio;
    use sustain_app_runtime::VolumePercent;

    fn window_of(widget: &impl IsA<gtk::Widget>) -> Option<gtk::Window> {
        widget.root().and_downcast::<gtk::Window>()
    }

    /// A main window, in a registered application as Sustain's is, with
    /// the top bar and its now-playing tile: the parts the mini player
    /// borrows.
    fn main_window_with_mini_player(
        app: &gtk::Application,
    ) -> (gtk::ApplicationWindow, Titlebar, MiniPlayer) {
        let runtime = crate::test_support::runtime_with_tracks(Vec::new());
        let controller = Rc::new(crate::command_controller::UiCommandController::new(
            runtime.clone(),
        ));
        let now_playing =
            NowPlayingView::new(runtime, controller, crate::test_support::artwork_loader());
        let titlebar = crate::titlebar::build_titlebar(
            now_playing.widget(),
            VolumePercent::from_clamped(VolumePercent::MAX),
        );
        let main_window = gtk::ApplicationWindow::new(app);
        main_window.set_child(Some(&titlebar.widget));
        main_window.present();
        let player = MiniPlayer::new(&main_window, titlebar.clone(), now_playing);
        (main_window, titlebar, player)
    }

    /// A registered application; each test names its own.
    fn app(name: &str) -> gtk::Application {
        let app = gtk::Application::builder()
            .application_id(format!(
                "io.github.open_sustain.sustain.MiniPlayerTest.{name}"
            ))
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(gio::Cancellable::NONE).expect("register");
        app
    }

    #[test]
    fn the_mini_player_borrows_the_tile_and_controls_and_gives_them_back() {
        crate::test_support::with_gtk(|| {
            let app = app("Borrow");
            let (main_window, titlebar, player) = main_window_with_mini_player(&app);
            let main: gtk::Window = main_window.clone().upcast();
            let next = titlebar.next_button();
            assert_eq!(window_of(&next).as_ref(), Some(&main));

            player.toggle();
            let mini = window_of(&next).expect("the mini player holds the controls");
            assert_ne!(mini, main);
            assert!(mini.has_css_class("mini-player"));
            assert!(mini.is_visible() && !main_window.is_visible());

            // Whatever shows the main window, such as the desktop raising
            // Sustain, takes everything back and hides the mini player.
            main_window.present();
            assert_eq!(window_of(&next).as_ref(), Some(&main));
            assert!(!mini.is_visible());

            player.toggle();
            assert_eq!(window_of(&next).as_ref(), Some(&mini));
            player.toggle();
            assert_eq!(window_of(&next).as_ref(), Some(&main));
            main_window.destroy();
        });
    }

    #[test]
    fn closing_either_window_closes_both() {
        crate::test_support::with_gtk(|| {
            let app = app("Close");
            let (_main_window, titlebar, player) = main_window_with_mini_player(&app);
            player.toggle();
            window_of(&titlebar.next_button())
                .expect("mini player")
                .close();
            assert!(
                app.windows().is_empty(),
                "closing the mini player closes Sustain"
            );

            let (main_window, titlebar, player) = main_window_with_mini_player(&app);
            player.toggle();
            player.toggle();
            assert_eq!(app.windows().len(), 2, "the hidden mini player stays ready");
            main_window.close();
            assert!(
                app.windows().is_empty(),
                "closing the main window takes the mini player"
            );
            drop(titlebar);
        });
    }
}
