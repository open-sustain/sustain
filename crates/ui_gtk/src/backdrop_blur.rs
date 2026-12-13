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
//! The blur is fed only the content within its reach. A render node holds
//! everything its widget draws, and GTK goes through every node it is
//! handed on every frame, once for each place the node is drawn: the whole
//! window's nodes for each copy of the content, on each frame of a scroll,
//! is most of what a frame costs. Each copy is cut down to the branches
//! that show in it first ([`cull`]).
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
use gtk::gsk;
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

impl Mirror {
    /// The part of the content this copy shows: its region, before the
    /// mirror.
    fn source(&self) -> graphene::Rect {
        // A scale is 1 or -1, so it is its own inverse.
        let unmirror = |scale: f32, offset: f32, start: f32, length: f32| {
            if scale < 0.0 {
                offset - (start + length)
            } else {
                start - offset
            }
        };
        graphene::Rect::new(
            unmirror(
                self.scale.0,
                self.offset.0,
                self.region.x(),
                self.region.width(),
            ),
            unmirror(
                self.scale.1,
                self.offset.1,
                self.region.y(),
                self.region.height(),
            ),
            self.region.width(),
            self.region.height(),
        )
    }
}

/// What of a render node shows within a region.
enum Culled {
    Nothing,
    /// The node as it is.
    Whole,
    /// The node without the branches outside the region.
    Part(gsk::RenderNode),
}

impl Culled {
    fn into_node(self, whole: &gsk::RenderNode) -> Option<gsk::RenderNode> {
        match self {
            Self::Nothing => None,
            Self::Whole => Some(whole.clone()),
            Self::Part(node) => Some(node),
        }
    }
}

/// `node` without the branches that lie wholly outside `region`. It draws
/// the same within `region`.
///
/// Only the nodes that place others are opened: containers, the clips of
/// scrolled content and flat transforms, which is how GTK arranges the
/// widgets of a window. Any other node that reaches into `region` is kept
/// whole.
fn cull(node: &gsk::RenderNode, region: &graphene::Rect) -> Culled {
    let bounds = node.bounds();
    if bounds.intersection(region).is_none() {
        return Culled::Nothing;
    }
    if region.contains_rect(&bounds) {
        return Culled::Whole;
    }
    if let Some(container) = node.downcast_ref::<gsk::ContainerNode>() {
        let children: Vec<gsk::RenderNode> = (0..container.n_children())
            .map(|index| container.child(index))
            .collect();
        let culled: Vec<Culled> = children.iter().map(|child| cull(child, region)).collect();
        if culled.iter().all(|child| matches!(child, Culled::Whole)) {
            return Culled::Whole;
        }
        let kept: Vec<gsk::RenderNode> = culled
            .into_iter()
            .zip(&children)
            .filter_map(|(culled, child)| culled.into_node(child))
            .collect();
        return if kept.is_empty() {
            Culled::Nothing
        } else {
            Culled::Part(gsk::ContainerNode::new(&kept).upcast())
        };
    }
    if let Some(clip) = node.downcast_ref::<gsk::ClipNode>() {
        return match cull(&clip.child(), region) {
            Culled::Part(child) => Culled::Part(gsk::ClipNode::new(&child, &clip.clip()).upcast()),
            other => other,
        };
    }
    if let Some(transformed) = node.downcast_ref::<gsk::TransformNode>() {
        let transform = transformed.transform();
        let flat = matches!(
            transform.category(),
            gsk::TransformCategory::Identity
                | gsk::TransformCategory::_2dTranslate
                | gsk::TransformCategory::_2dAffine
                | gsk::TransformCategory::_2d
        );
        if flat && let Ok(inverse) = transform.clone().invert() {
            let region = inverse.transform_bounds(region);
            return match cull(&transformed.child(), &region) {
                Culled::Part(child) => {
                    Culled::Part(gsk::TransformNode::new(&child, &transform).upcast())
                }
                other => other,
            };
        }
    }
    Culled::Whole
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
                        let Some(shown) = cull(&node, &mirror.source()).into_node(&node) else {
                            continue;
                        };
                        snapshot.push_clip(&mirror.region);
                        snapshot.save();
                        snapshot.translate(&graphene::Point::new(mirror.offset.0, mirror.offset.1));
                        snapshot.scale(mirror.scale.0, mirror.scale.1);
                        snapshot.append_node(&shown);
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

    use gtk::prelude::*;
    use gtk::{gdk, gsk};

    use super::{BLUR_REACH, Culled, Mirror, cull, mirrors};

    fn patch(x: f32, y: f32, width: f32, height: f32) -> gsk::RenderNode {
        gsk::ColorNode::new(&gdk::RGBA::BLACK, &graphene::Rect::new(x, y, width, height)).upcast()
    }

    #[test]
    fn a_copy_shows_the_content_its_region_mirrors() {
        // Past the bottom edge of content 800 tall: the 18 px below it show
        // the 18 px above it.
        let below = Mirror {
            region: graphene::Rect::new(100.0, 800.0, 300.0, 18.0),
            scale: (1.0, -1.0),
            offset: (0.0, 1600.0),
        };
        assert_eq!(
            below.source(),
            graphene::Rect::new(100.0, 782.0, 300.0, 18.0)
        );
        let unmirrored = Mirror {
            scale: (1.0, 1.0),
            offset: (0.0, 0.0),
            ..below
        };
        assert_eq!(unmirrored.source(), below.region);
    }

    #[test]
    fn culling_keeps_only_the_branches_that_show_in_the_region() {
        // Rows 20 px tall scrolled 30 px up inside a list, as a scrolled
        // list draws them: a clip around a translation of the rows.
        let rows: Vec<gsk::RenderNode> = (0..50)
            .map(|row| patch(0.0, row as f32 * 20.0, 400.0, 20.0))
            .collect();
        let scrolled = gsk::TransformNode::new(
            gsk::ContainerNode::new(&rows),
            &gsk::Transform::new().translate(&graphene::Point::new(0.0, -30.0)),
        );
        let list = gsk::ClipNode::new(scrolled, &graphene::Rect::new(0.0, 0.0, 400.0, 600.0));
        let window: gsk::RenderNode =
            gsk::ContainerNode::new(&[patch(500.0, 0.0, 100.0, 600.0), list.upcast()]).upcast();

        // A bar over the top 40 px of the list: rows 1 to 3 show under it.
        let culled = cull(&window, &graphene::Rect::new(0.0, 0.0, 400.0, 40.0));
        assert!(
            matches!(culled, Culled::Part(_)),
            "only a part of the window shows under the bar"
        );
        let shown = culled.into_node(&window).expect("the part that shows");
        let window = shown.downcast_ref::<gsk::ContainerNode>().expect("window");
        assert_eq!(window.n_children(), 1, "the patch beside the list is gone");
        let list = window.child(0);
        let list = list.downcast_ref::<gsk::ClipNode>().expect("list clip");
        let scrolled = list.child();
        let scrolled = scrolled
            .downcast_ref::<gsk::TransformNode>()
            .expect("scroll offset");
        let rows = scrolled.child();
        let rows = rows.downcast_ref::<gsk::ContainerNode>().expect("rows");
        assert_eq!(rows.n_children(), 3);
        assert_eq!(rows.child(0).bounds().y(), 20.0);
        assert_eq!(rows.child(2).bounds().y(), 60.0);
    }

    #[test]
    fn culling_leaves_alone_what_shows_whole_and_drops_what_does_not_show() {
        let node = patch(10.0, 10.0, 20.0, 20.0);
        let around = graphene::Rect::new(0.0, 0.0, 100.0, 100.0);
        assert!(matches!(cull(&node, &around), Culled::Whole));
        let elsewhere = graphene::Rect::new(200.0, 0.0, 100.0, 100.0);
        assert!(matches!(cull(&node, &elsewhere), Culled::Nothing));
    }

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
