// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! The sidebar collapse/expand controller: owns `app.show-sidebar`, the main
//! menu's Show Sidebar, snaps the GtkPaned position instantly between
//! collapsed and the remembered expanded width, and keeps the action's
//! state honest across menu, keyboard, and drag-to-close gestures.

use super::*;

/// The application action, stateful, that shows the sidebar.
pub(crate) const SHOW_SIDEBAR_ACTION: &str = "show-sidebar";

/// Owns the sidebar collapse / expand state, the action that drives it,
/// and the last manually-set expanded width so a user who drag-resized
/// the sidebar keeps that width on re-expand.
///
/// State transitions snap the [`gtk::Paned`]'s position instantly —
/// the right-hand content column hosts views (Albums grid, track
/// table virtualisation) whose layout cost makes a continuously-
/// resizing animation visibly choppy. An instant flip is also closer
/// to the iTunes 11 sidebar toggle, which had no slide animation.
#[derive(Clone)]
pub(crate) struct SidebarCollapseController {
    inner: Rc<SidebarCollapseControllerInner>,
}

struct SidebarCollapseControllerInner {
    paned: gtk::Paned,
    /// `app.show-sidebar`. Its state is derived from the `Paned`'s
    /// position on every change, never an independent state; activating
    /// it toggles the sidebar.
    show_action: gio::SimpleAction,
    /// Last width the sidebar held while expanded. Restored on the next
    /// expand and persisted at shutdown. The `Paned`'s own `position`
    /// (`0` == collapsed) is the single source of truth for *visibility*;
    /// this only remembers where to reopen to.
    last_expanded_position: Cell<i32>,
}

impl SidebarCollapseController {
    pub(super) fn new(
        paned: gtk::Paned,
        initial_collapsed: bool,
        initial_width: Option<u32>,
    ) -> Self {
        let show_action = gio::SimpleAction::new_stateful(
            SHOW_SIDEBAR_ACTION,
            None,
            &(!initial_collapsed).to_variant(),
        );

        // Clamp the persisted width back into the legal band. The
        // domain stores whatever the user last set; the UI is the
        // authority on min/max, so out-of-band values are silently
        // pulled into range rather than rejected.
        let expanded_width = initial_width
            .map(|width| (width as i32).clamp(SIDEBAR_MIN_WIDTH, SIDEBAR_MAX_WIDTH))
            .unwrap_or(SIDEBAR_DEFAULT_WIDTH);

        let inner = Rc::new(SidebarCollapseControllerInner {
            paned: paned.clone(),
            show_action: show_action.clone(),
            last_expanded_position: Cell::new(expanded_width),
        });

        // Apply the persisted collapsed state.
        if initial_collapsed {
            inner.paned.set_position(0);
        } else {
            inner.paned.set_position(expanded_width);
        }

        // The `Paned` position is the single source of truth for sidebar
        // visibility, so every change funnels through here — drag-to-zero,
        // menu, keyboard shortcut, restore-from-settings. This is what
        // keeps the action's state honest after a drag-to-close gesture
        // (issue #56), and tracks the chosen width for the next expand.
        let inner_for_position = inner.clone();
        inner.paned.connect_position_notify(move |content_area| {
            let position = content_area.position();
            if position > 0 {
                inner_for_position.last_expanded_position.set(position);
            }
            let shown = (position > 0).to_variant();
            // Only on a change: a drag-resize moves the position per pixel.
            if inner_for_position.show_action.state().as_ref() != Some(&shown) {
                inner_for_position.show_action.set_state(&shown);
            }
        });

        // Weakly: the controller holds the action.
        let inner_for_activate = Rc::downgrade(&inner);
        show_action.connect_activate(move |_, _| {
            if let Some(inner) = inner_for_activate.upgrade() {
                SidebarCollapseController { inner }.toggle();
            }
        });

        Self { inner }
    }

    /// `app.show-sidebar`, for the application to register.
    pub(crate) fn show_action(&self) -> gio::SimpleAction {
        self.inner.show_action.clone()
    }

    pub(super) fn is_collapsed(&self) -> bool {
        self.inner.paned.position() == 0
    }

    /// The last manually-set expanded width, in pixels. Used at
    /// shutdown to persist the user's preferred sidebar width. Always
    /// the expanded width — collapsing does not zero this out, so
    /// re-expanding restores the same value on next launch.
    pub(super) fn expanded_width(&self) -> u32 {
        self.inner.last_expanded_position.get().max(0) as u32
    }

    /// No-op when the sidebar is already visible. Used by shortcuts
    /// that need the sidebar on-screen for their UI affordance to be
    /// visible (e.g. Ctrl+N's armed inline rename of a new playlist
    /// row).
    pub(crate) fn expand_if_collapsed(&self) {
        if self.is_collapsed() {
            self.toggle();
        }
    }

    /// Hide the sidebar when it shows, show it at its last width when it
    /// is hidden.
    fn toggle(&self) {
        // Move the splitter; the position-notify handler installed in
        // `new` updates the action's state and records the expanded width,
        // so collapse-by-menu and collapse-by-drag stay in lockstep.
        let target = if self.is_collapsed() {
            self.inner
                .last_expanded_position
                .get()
                .max(SIDEBAR_MIN_WIDTH)
        } else {
            0
        };
        self.inner.paned.set_position(target);
    }
}
