// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! One line of text whose size follows its font, never its text.
//!
//! A [`gtk::Label`] asks for a new size with every new text, and the
//! request climbs to the window: the whole chain of containers above it is
//! measured and allocated again. A view that recycles its widgets while it
//! scrolls, such as the album grid handing a row of tiles on to other
//! albums, pays that on every frame, and shapes each new text once more
//! just to measure it.
//!
//! A text line is as high as a line of its font and as wide as it is
//! given, with its text ellipsized to fit. A new text only redraws it, and
//! is shaped when it is first drawn.
//!
//! The text takes the widget's CSS font and `color` (node name
//! `text-line`).

use std::cell::RefCell;

use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{glib, graphene, pango};

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct TextLine {
        pub(super) text: RefCell<String>,
        /// The text laid out for drawing, from the first draw on. It is
        /// made from the widget's own Pango context, which GTK keeps in
        /// step with the widget's font and display, and the layout follows
        /// every change of that context.
        pub(super) layout: RefCell<Option<pango::Layout>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for TextLine {
        const NAME: &'static str = "SustainTextLine";
        type Type = super::TextLine;
        type ParentType = gtk::Widget;

        fn class_init(klass: &mut Self::Class) {
            klass.set_css_name("text-line");
            klass.set_accessible_role(gtk::AccessibleRole::Label);
        }
    }

    impl ObjectImpl for TextLine {}

    impl WidgetImpl for TextLine {
        fn measure(&self, orientation: gtk::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            let size = match orientation {
                gtk::Orientation::Horizontal => 0,
                _ => {
                    let metrics = self.obj().pango_context().metrics(None, None);
                    (metrics.ascent() + metrics.descent() + pango::SCALE - 1) / pango::SCALE
                }
            };
            (size, size, -1, -1)
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            self.obj().snapshot_text(snapshot);
        }
    }
}

glib::wrapper! {
    pub struct TextLine(ObjectSubclass<imp::TextLine>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl TextLine {
    pub(crate) fn new(text: &str) -> Self {
        let line: Self = glib::Object::new();
        line.set_text(text);
        line
    }

    pub(crate) fn set_text(&self, text: &str) {
        let imp = self.imp();
        if *imp.text.borrow() == text {
            return;
        }
        text.clone_into(&mut imp.text.borrow_mut());
        if let Some(layout) = imp.layout.borrow().as_ref() {
            layout.set_text(text);
        }
        self.update_property(&[gtk::accessible::Property::Label(text)]);
        self.queue_draw();
    }

    #[cfg(test)]
    pub(crate) fn text(&self) -> String {
        self.imp().text.borrow().clone()
    }

    fn snapshot_text(&self, snapshot: &gtk::Snapshot) {
        let imp = self.imp();
        let text = imp.text.borrow();
        let (width, height) = (self.width(), self.height());
        if text.is_empty() || width <= 0 {
            return;
        }

        let mut layout_slot = imp.layout.borrow_mut();
        let layout = layout_slot.get_or_insert_with(|| {
            let layout = pango::Layout::new(&self.pango_context());
            layout.set_text(&text);
            layout.set_ellipsize(pango::EllipsizeMode::End);
            layout.set_single_paragraph_mode(true);
            layout
        });
        layout.set_width(width * pango::SCALE);
        layout.set_alignment(if self.direction() == gtk::TextDirection::Rtl {
            pango::Alignment::Right
        } else {
            pango::Alignment::Left
        });
        let (_, logical) = layout.pixel_extents();
        let y = ((height - logical.height()) / 2).max(0);

        snapshot.push_clip(&graphene::Rect::new(0.0, 0.0, width as f32, height as f32));
        snapshot.save();
        snapshot.translate(&graphene::Point::new(0.0, y as f32));
        snapshot.append_layout(layout, &self.color());
        snapshot.restore();
        snapshot.pop();
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use gtk::prelude::*;

    use super::TextLine;

    #[test]
    fn a_text_line_is_as_high_as_its_font_whatever_its_text() {
        crate::test_support::with_gtk(|| {
            let label = gtk::Label::new(Some("Album"));
            let line = TextLine::new("");
            let height = line.measure(gtk::Orientation::Vertical, -1);
            assert_eq!(height.0, label.measure(gtk::Orientation::Vertical, -1).0);

            line.set_text("A ludicrously long album title that would overflow a tile");
            assert_eq!(line.measure(gtk::Orientation::Vertical, -1), height);
            assert_eq!(line.measure(gtk::Orientation::Horizontal, -1).1, 0);
        });
    }

    #[test]
    fn a_new_text_is_drawn_without_a_new_layout() {
        crate::test_support::with_gtk(|| {
            let line = TextLine::new("Moon Safari");
            let window = gtk::Window::new();
            window.set_child(Some(&line));
            window.present();
            let context = gtk::glib::MainContext::default();
            let clock = window.frame_clock().expect("a presented window's clock");
            let count = |connect: &dyn Fn(Box<dyn Fn()>)| {
                let counter = Rc::new(Cell::new(0));
                let counted = counter.clone();
                connect(Box::new(move || counted.set(counted.get() + 1)));
                counter
            };
            // Let the window's first frames pass.
            let settled = count(&|bump| {
                clock.connect_paint(move |_| bump());
            });
            for _ in 0..200 {
                if settled.get() > 0 && !context.pending() {
                    break;
                }
                context.iteration(true);
            }

            let layouts = count(&|bump| {
                clock.connect_layout(move |_| bump());
            });
            let paints = count(&|bump| {
                clock.connect_paint(move |_| bump());
            });
            line.set_text("Talkie Walkie");
            for _ in 0..200 {
                if paints.get() > 0 {
                    break;
                }
                context.iteration(true);
            }
            assert_eq!(line.text(), "Talkie Walkie");
            assert!(paints.get() > 0, "the new text is drawn");
            assert_eq!(layouts.get(), 0, "and nothing is laid out again");
            window.destroy();
        });
    }
}
