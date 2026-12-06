// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! The cover colours of the album sections the Artists view shows.
//!
//! Each section is tinted like the Albums view's open album, in its own
//! cover's colours. GTK styles a widget only through CSS, so a section
//! takes a class named after its palette, and one provider, installed for
//! the display while it has rules, holds the rules of every palette a
//! section shows. A section that changes palette changes class at once;
//! the provider catches up before the next frame is drawn, rebuilt once
//! however many sections changed.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fmt::Write as _;
use std::rc::Rc;

use gtk::{gdk, glib};

use crate::albums::palette_css;
use crate::artwork_color::ArtworkPalette;

/// The palettes shown, shared by the view's sections.
#[derive(Clone, Default)]
pub(super) struct SectionPalettes {
    inner: Rc<Inner>,
}

#[derive(Default)]
struct Inner {
    provider: gtk::CssProvider,
    /// How many sections show each palette.
    shown: RefCell<HashMap<ArtworkPalette, usize>>,
    sync_queued: Cell<bool>,
    /// The display the provider is installed for, once it is.
    display: RefCell<Option<gdk::Display>>,
}

impl SectionPalettes {
    /// Count a section showing `palette`, and give the class that tints it.
    pub(super) fn acquire(&self, palette: ArtworkPalette) -> String {
        let mut shown = self.inner.shown.borrow_mut();
        let count = shown.entry(palette).or_default();
        *count += 1;
        if *count == 1 {
            self.queue_sync();
        }
        palette_class(palette)
    }

    /// Count a section no longer showing `palette`. Its rules stay until
    /// the provider is next rebuilt: they match no section meanwhile.
    pub(super) fn release(&self, palette: ArtworkPalette) {
        let mut shown = self.inner.shown.borrow_mut();
        if let Some(count) = shown.get_mut(&palette) {
            *count -= 1;
            if *count == 0 {
                shown.remove(&palette);
            }
        }
    }

    /// Rebuild the provider once the sections changing palette now are
    /// done: ahead of the frame they are drawn in, which runs at a lower
    /// priority.
    fn queue_sync(&self) {
        if self.inner.sync_queued.replace(true) {
            return;
        }
        let inner = Rc::downgrade(&self.inner);
        glib::idle_add_local_full(glib::Priority::HIGH_IDLE, move || {
            if let Some(inner) = inner.upgrade() {
                inner.sync_queued.set(false);
                inner.sync();
            }
            glib::ControlFlow::Break
        });
    }

    /// The rules the provider holds now.
    #[cfg(test)]
    fn css(&self) -> String {
        self.inner.css()
    }
}

impl Inner {
    fn sync(&self) {
        self.provider.load_from_string(&self.css());
        if self.display.borrow().is_none()
            && let Some(display) = gdk::Display::default()
        {
            gtk::style_context_add_provider_for_display(
                &display,
                &self.provider,
                gtk::STYLE_PROVIDER_PRIORITY_APPLICATION + 2,
            );
            self.display.replace(Some(display));
        }
    }

    fn css(&self) -> String {
        let mut css = String::new();
        for &palette in self.shown.borrow().keys() {
            let scope = format!(".{}", palette_class(palette));
            let _infallible = write!(css, "{}", palette_css(&scope, palette));
        }
        css
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        if let Some(display) = self.display.take() {
            gtk::style_context_remove_provider_for_display(&display, &self.provider);
        }
    }
}

/// The class of the sections `palette` tints: named after its colours, so
/// two albums of the same colours share it.
fn palette_class(palette: ArtworkPalette) -> String {
    let hex = |css: String| css.trim_start_matches('#').to_owned();
    format!(
        "artist-album-palette-{}-{}-{}",
        hex(palette.background_css()),
        hex(palette.foreground_css()),
        hex(palette.secondary_css()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::artwork_color::{ArtworkPaletteComponents, RgbColorComponents};

    fn palette(red: u8) -> ArtworkPalette {
        let color = |red| RgbColorComponents {
            red,
            green: 0x20,
            blue: 0x30,
        };
        ArtworkPalette::from_components(ArtworkPaletteComponents {
            background: color(red),
            foreground: color(0xff),
            secondary: color(0xcc),
            accent: color(0x80),
        })
    }

    #[test]
    fn a_palette_is_styled_while_a_section_shows_it() {
        crate::test_support::with_gtk(|| {
            let palettes = SectionPalettes::default();
            let class = palettes.acquire(palette(0x10));
            assert_eq!(class, "artist-album-palette-102030-ff2030-cc2030");
            palettes.acquire(palette(0x10));
            palettes.acquire(palette(0x40));
            assert!(palettes.css().contains(&format!(".{class} {{")));

            palettes.release(palette(0x10));
            assert!(palettes.css().contains(&class), "another section shows it");
            palettes.release(palette(0x10));
            assert!(!palettes.css().contains(&class));
            assert!(palettes.css().contains("artist-album-palette-402030"));
        });
    }
}
