// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! A surface floating over content, drawn as frosted glass: the content
//! behind it shows through blurred, under the surface's own child. The
//! status bar floats over the bottom of the content this way (#316), and
//! the play-queue popover over the window. A window's copy holds its
//! titlebar and content but not its popovers, so the popover never blurs
//! itself.
//!
//! GTK has no CSS backdrop filter, so the widget draws that content itself,
//! from a [`gtk::WidgetPaintable`] of the widget it floats over: clipped to
//! its own bounds, shifted so the part right behind it lines up, blurred.
//! The shift is the widget's position in the content's coordinates, which
//! GTK also knows across a popover's own surface. The paintable renders
//! the content's cached render node, so following a scroll costs the blur
//! of the widget's own area, not a second redraw of the content. It reports
//! a change one frame after the content draws it, so the blurred copy
//! trails a scroll by a frame.
//!
//! A blur averages each point with its neighbours. Past the content's
//! edges there is nothing, so frost next to a window edge would fade
//! towards the sharp content under it (#415). The blur is fed the content
//! mirrored across each edge it ends at instead: the edge continues the
//! picture that ends there, and the frost is even up to it.
//!
//! A surface with rounded corners, such as the status pill, sets its
//! radius ([`BackdropBlur::set_corner_radius`]) so the frost ends where
//! its CSS border does.
//!
//! GTK refreshes a paintable's copy on every frame its widget draws, so the
//! paintable follows the content only while this widget is mapped: a closed
//! popover costs nothing.

use std::cell::{Cell, OnceCell};

use gtk::glib;
use gtk::graphene;
use gtk::prelude::*;
use gtk::subclass::prelude::*;

/// Blur radius, in logical pixels.
const BLUR_RADIUS: f64 = 12.0;

/// How far the blur reaches: GSK's radius is two standard deviations, and
/// past three the Gaussian's weight is negligible.
const BLUR_REACH: f32 = 1.5 * BLUR_RADIUS as f32;

/// One copy of the content for the blur: the part of the blurred area it
/// fills, and the mirror that maps the content there, per axis as
/// `x' = scale * x + offset`.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Mirror {
    region: graphene::Rect,
    scale: (f32, f32),
    offset: (f32, f32),
}

/// The copies of content covering `extent` that fill `area`: the content
/// itself, and past each edge of `extent` that `area` crosses, the content
/// mirrored across that edge, up to the blur's reach.
fn mirrors(extent: &graphene::Rect, area: &graphene::Rect) -> Vec<Mirror> {
    // Per axis: (scale, offset, start, end) of the span before the
    // content, the content, and the span after it.
    let spans = |start: f32, end: f32| {
        [
            (-1.0, 2.0 * start, start - BLUR_REACH, start),
            (1.0, 0.0, start, end),
            (-1.0, 2.0 * end, end, end + BLUR_REACH),
        ]
    };
    let mut copies = Vec::new();
    for (scale_x, offset_x, left, right) in spans(extent.x(), extent.x() + extent.width()) {
        for (scale_y, offset_y, top, bottom) in spans(extent.y(), extent.y() + extent.height()) {
            let span = graphene::Rect::new(left, top, right - left, bottom - top);
            if let Some(region) = span.intersection(area)
                && region.width() > 0.0
                && region.height() > 0.0
            {
                copies.push(Mirror {
                    region,
                    scale: (scale_x, scale_y),
                    offset: (offset_x, offset_y),
                });
            }
        }
    }
    copies
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct BackdropBlur {
        /// The widget this one floats over.
        pub(super) content: glib::WeakRef<gtk::Widget>,
        /// A copy of `content`, following it while this widget is mapped.
        pub(super) backdrop: OnceCell<gtk::WidgetPaintable>,
        /// The radius of the frost's corners, in logical pixels.
        pub(super) corner_radius: Cell<f32>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for BackdropBlur {
        const NAME: &'static str = "SustainBackdropBlur";
        type Type = super::BackdropBlur;
        type ParentType = gtk::Widget;

        fn class_init(klass: &mut Self::Class) {
            klass.set_layout_manager_type::<gtk::BinLayout>();
        }
    }

    impl ObjectImpl for BackdropBlur {
        fn dispose(&self) {
            if let Some(backdrop) = self.backdrop.get() {
                backdrop.set_widget(None::<&gtk::Widget>);
            }
            while let Some(child) = self.obj().first_child() {
                child.unparent();
            }
        }
    }

    impl WidgetImpl for BackdropBlur {
        fn map(&self) {
            self.parent_map();
            if let Some(backdrop) = self.backdrop.get() {
                backdrop.set_widget(self.content.upgrade().as_ref());
            }
        }

        fn unmap(&self) {
            if let Some(backdrop) = self.backdrop.get() {
                backdrop.set_widget(None::<&gtk::Widget>);
            }
            self.parent_unmap();
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let widget = self.obj();
            if let Some(backdrop) = self.backdrop.get()
                && let Some(content) = backdrop.widget()
                && let Some(origin) = widget.compute_point(&content, &graphene::Point::zero())
            {
                let bounds =
                    graphene::Rect::new(0.0, 0.0, widget.width() as f32, widget.height() as f32);
                // The content, recorded once in this widget's coordinates,
                // and drawn into the blur as often as its mirrors need.
                let (width, height) = (content.width() as f32, content.height() as f32);
                let extent = graphene::Rect::new(-origin.x(), -origin.y(), width, height);
                let recording = gtk::Snapshot::new();
                recording.translate(&graphene::Point::new(extent.x(), extent.y()));
                backdrop.snapshot(&recording, f64::from(width), f64::from(height));
                if let Some(node) = recording.to_node() {
                    snapshot.push_rounded_clip(&gtk::gsk::RoundedRect::from_rect(
                        bounds,
                        self.corner_radius.get(),
                    ));
                    snapshot.push_blur(BLUR_RADIUS);
                    // Only the content within the blur's reach of this
                    // widget goes into the blur's offscreen.
                    let reach = bounds.inset_r(-BLUR_REACH, -BLUR_REACH);
                    for mirror in mirrors(&extent, &reach) {
                        snapshot.push_clip(&mirror.region);
                        snapshot.save();
                        snapshot.translate(&graphene::Point::new(mirror.offset.0, mirror.offset.1));
                        snapshot.scale(mirror.scale.0, mirror.scale.1);
                        snapshot.append_node(&node);
                        snapshot.restore();
                        snapshot.pop();
                    }
                    snapshot.pop();
                    snapshot.pop();
                }
            }
            self.parent_snapshot(snapshot);
        }
    }
}

glib::wrapper! {
    pub struct BackdropBlur(ObjectSubclass<imp::BackdropBlur>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl BackdropBlur {
    /// `child` drawn over the part of `content` behind this widget, blurred.
    /// The widget is meant to float over `content`: in a [`gtk::Overlay`]
    /// on it, or in a popover anchored inside it.
    pub(crate) fn new(child: &impl IsA<gtk::Widget>, content: &impl IsA<gtk::Widget>) -> Self {
        let blur: Self = glib::Object::new();
        child.set_parent(&blur);
        let imp = blur.imp();
        imp.content.set(Some(content.upcast_ref()));
        let backdrop = gtk::WidgetPaintable::new(None::<&gtk::Widget>);
        backdrop.connect_invalidate_contents(glib::clone!(
            #[weak]
            blur,
            move |_| blur.queue_draw()
        ));
        imp.backdrop
            .set(backdrop)
            .expect("a new backdrop blur has no backdrop yet");
        blur
    }

    /// Rounds the frost's corners to `radius`, the radius its child's CSS
    /// draws its border with.
    pub(crate) fn set_corner_radius(&self, radius: f32) {
        if self.imp().corner_radius.replace(radius) != radius {
            self.queue_draw();
        }
    }
}

#[cfg(test)]
mod tests {
    use gtk::graphene;

    use super::{BLUR_REACH, mirrors};

    #[test]
    fn a_bar_along_the_bottom_edge_is_fed_the_content_mirrored_past_it() {
        let content = graphene::Rect::new(0.0, 0.0, 1000.0, 800.0);
        // A status bar along the bottom edge, as wide as the content, grown
        // by the blur's reach: past the left, right and bottom edges.
        let bar = graphene::Rect::new(0.0, 760.0, 1000.0, 40.0).inset_r(-BLUR_REACH, -BLUR_REACH);
        let copies = mirrors(&content, &bar);
        // The content, three edges and the two bottom corners.
        assert_eq!(copies.len(), 6);
        let filled: f32 = copies
            .iter()
            .map(|copy| copy.region.width() * copy.region.height())
            .sum();
        assert!((filled - bar.width() * bar.height()).abs() < 1e-2);
        // Each copy draws from inside the content, next to its edge.
        for copy in &copies {
            let corner = graphene::Point::new(
                copy.scale.0 * (copy.region.x() + 1.0) + copy.offset.0,
                copy.scale.1 * (copy.region.y() + 1.0) + copy.offset.1,
            );
            assert!(content.contains_point(&corner), "{copy:?}");
        }
        // Below the bottom edge, a point 5 px out shows the row 5 px in.
        let below = copies
            .iter()
            .find(|copy| copy.scale == (1.0, -1.0))
            .expect("a copy past the bottom edge");
        assert_eq!(below.scale.1 * 805.0 + below.offset.1, 795.0);
    }

    #[test]
    fn a_surface_well_inside_the_content_is_fed_the_content_alone() {
        let content = graphene::Rect::new(0.0, 0.0, 1000.0, 800.0);
        let popover =
            graphene::Rect::new(200.0, 200.0, 300.0, 400.0).inset_r(-BLUR_REACH, -BLUR_REACH);
        let copies = mirrors(&content, &popover);
        assert_eq!(copies.len(), 1);
        assert_eq!(copies[0].scale, (1.0, 1.0));
        assert_eq!(copies[0].region, popover);
    }
}
