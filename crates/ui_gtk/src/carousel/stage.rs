// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! The stage of a Carousel: it draws the covers where [`geometry`]
//! stands them, each over its reflection, glides from one album to the
//! next, and takes the pointer and the keys.
//!
//! The covers are drawn on the stage's own background, the theme's, and
//! their reflections, the stage mirrored across the floor line, fade out
//! by their own transparency, so the stage follows the theme with no
//! colour of its own.
//!
//! Textures come from the shared [`ArtworkLoader`], tile-sized; the cover
//! at rest at the centre is drawn from the larger detail texture once it
//! arrives. The stage keeps only the textures of the covers near the
//! centre, so a long flip through the library holds no more than a
//! stage's worth.

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::{HashMap, HashSet};

use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{gdk, glib, graphene, gsk};

use super::geometry::{self, Placement};
use crate::albums::ALBUM_COVER_PLACEHOLDER_ICON;
use crate::artwork_loader::{ArtworkLoader, ArtworkSource};

/// How quickly the stage closes on the album it moves to: the time, in
/// seconds, in which it covers about two thirds of the way left.
const GLIDE_TIME_CONSTANT: f64 = 0.09;
/// How close to its album the stage comes before it settles there.
const SETTLE_DISTANCE: f64 = 0.002;
/// The longest step a late frame takes, in seconds, so a stall does not
/// jump the stage.
const LONGEST_FRAME: f64 = 0.1;
/// The gap between a cover and its reflection, in logical pixels.
const REFLECTION_GAP: f32 = 1.0;
/// How opaque a reflection starts, at the cover's foot.
const REFLECTION_OPACITY: f32 = 0.32;
/// How far below the floor line the reflections fade out, in cover sides.
const REFLECTION_SHARE: f32 = 0.33;
/// How opaque the face of an album without a cover is, in the theme's
/// text colour, and its icon.
const PLACEHOLDER_FACE_OPACITY: f32 = 0.07;
const PLACEHOLDER_ICON_OPACITY: f32 = 0.35;
/// Logical side of the cached placeholder cover texture, sized to stay
/// crisp at the default strip height while still sharing the same
/// `GskTextureNode` path as album covers.
const PLACEHOLDER_TEXTURE_SIDE: i32 = 264;
/// How many albums Page Up and Page Down move by.
const PAGE_STEP: usize = 10;

/// Who moved the stage to its album.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Mover {
    /// The user, on the stage or its slider.
    User,
    /// The list the stage follows, or a new set of albums.
    List,
}

type MovedCallback = Box<dyn Fn(usize)>;
type ArrivedCallback = Box<dyn Fn(usize)>;
type ActivatedCallback = Box<dyn Fn(usize)>;
type MenuRequestedCallback = Box<dyn Fn(usize, f64, f64)>;

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct CarouselStage {
        pub(super) artwork_loader: OnceCell<ArtworkLoader>,
        /// Each album's cover, `None` for one without a source to read.
        pub(super) covers: RefCell<Vec<Option<ArtworkSource>>>,
        /// The album at the centre: a fraction while the stage glides.
        pub(super) position: Cell<f64>,
        /// The album the stage glides to, or rests at.
        pub(super) target: Cell<usize>,
        /// Whether a glide is under way, its frames ticking.
        pub(super) gliding: Cell<bool>,
        /// The time of the glide's last frame, in microseconds.
        pub(super) last_frame_time: Cell<Option<i64>>,
        /// The tile textures of the albums near the centre, by album; `None`
        /// for an album without a cover.
        pub(super) textures: RefCell<HashMap<usize, Option<gdk::Texture>>>,
        /// The albums whose tile texture is on its way.
        pub(super) requested: RefCell<HashSet<usize>>,
        /// The detail texture of the album at rest at the centre.
        pub(super) detail: RefCell<Option<(usize, gdk::Texture)>>,
        /// Counts the sets of covers, so artwork for a set replaced since
        /// it was asked for is dropped.
        pub(super) generation: Cell<u64>,
        /// Cached placeholder cover texture for `(theme foreground, scale_factor)`.
        pub(super) placeholder: RefCell<Option<(gdk::RGBA, i32, gdk::Texture)>>,
        /// The album hit by the first press of a click sequence, so the
        /// second press of a double-click activates that same cover even
        /// while the stage is already gliding toward it.
        pub(super) clicked_album: Cell<Option<usize>>,
        /// Whether the user's choice of the target is still on its way to
        /// the centre, its arrival yet to be told.
        pub(super) arrival_owed: Cell<bool>,
        pub(super) moved: OnceCell<MovedCallback>,
        pub(super) arrived: OnceCell<ArrivedCallback>,
        pub(super) activated: OnceCell<ActivatedCallback>,
        pub(super) menu_requested: OnceCell<MenuRequestedCallback>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for CarouselStage {
        const NAME: &'static str = "SustainCarouselStage";
        type Type = super::CarouselStage;
        type ParentType = gtk::Widget;

        fn class_init(klass: &mut Self::Class) {
            klass.set_css_name("carouselstage");
            klass.set_accessible_role(gtk::AccessibleRole::Group);
        }
    }

    impl ObjectImpl for CarouselStage {}

    impl WidgetImpl for CarouselStage {
        fn size_allocate(&self, width: i32, height: i32, baseline: i32) {
            self.parent_size_allocate(width, height, baseline);
            // More room shows more covers.
            self.obj().load_near_centre();
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            self.obj().draw(snapshot);
        }
    }
}

glib::wrapper! {
    pub struct CarouselStage(ObjectSubclass<imp::CarouselStage>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl CarouselStage {
    pub(super) fn new(artwork_loader: ArtworkLoader) -> Self {
        let stage: Self = glib::Object::new();
        stage
            .imp()
            .artwork_loader
            .set(artwork_loader)
            .unwrap_or_else(|_| unreachable!("a new stage has no loader yet"));
        stage.set_focusable(true);
        stage.set_hexpand(true);
        stage.set_vexpand(true);
        stage.install_input();
        stage
    }

    /// Calls `moved` with the album the stage moves to, each time it moves
    /// to another. Call once.
    pub(super) fn connect_moved(&self, moved: impl Fn(usize) + 'static) {
        let first = self.imp().moved.set(Box::new(moved)).is_ok();
        assert!(first, "a stage tells one listener of its moves");
    }

    /// Calls `arrived` with the album the user chose once the glide settles
    /// at its target: never mid-animation, and only where the flipping ends
    /// for a run of albums flipped past. Call once.
    pub(super) fn connect_arrived(&self, arrived: impl Fn(usize) + 'static) {
        let first = self.imp().arrived.set(Box::new(arrived)).is_ok();
        assert!(first, "a stage tells one listener of its arrivals");
    }

    /// Calls `activated` with the album whose cover was double-clicked.
    /// Call once.
    pub(super) fn connect_activated(&self, activated: impl Fn(usize) + 'static) {
        let first = self.imp().activated.set(Box::new(activated)).is_ok();
        assert!(first, "a stage tells one listener of its activations");
    }

    /// Calls `menu_requested` with the album whose cover was
    /// right-clicked, and where, in the stage. Call once.
    pub(super) fn connect_menu_requested(
        &self,
        menu_requested: impl Fn(usize, f64, f64) + 'static,
    ) {
        let first = self
            .imp()
            .menu_requested
            .set(Box::new(menu_requested))
            .is_ok();
        assert!(first, "a stage tells one listener of its menu requests");
    }

    /// The album the stage glides to, or rests at.
    pub(super) fn target(&self) -> usize {
        self.imp().target.get()
    }

    /// Shows `covers`, a new set of albums, at rest at `target`.
    pub(super) fn set_covers(&self, covers: Vec<Option<ArtworkSource>>, target: usize) {
        let imp = self.imp();
        let target = target.min(covers.len().saturating_sub(1));
        imp.generation.set(imp.generation.get().wrapping_add(1));
        imp.covers.replace(covers);
        imp.textures.borrow_mut().clear();
        imp.requested.borrow_mut().clear();
        imp.detail.replace(None);
        imp.clicked_album.set(None);
        imp.arrival_owed.set(false);
        imp.target.set(target);
        imp.position.set(target as f64);
        self.load_near_centre();
        self.load_detail();
        self.queue_draw();
        self.announce(target);
    }

    /// Forgets every texture and reads them again, for covers that
    /// changed.
    pub(super) fn reload_artwork(&self) {
        let covers = self.imp().covers.borrow().clone();
        let target = self.target();
        let arrival_owed = self.arrival_owed();
        self.set_covers(covers, target);
        // The same albums, at rest at the user's choice.
        self.imp().arrival_owed.set(arrival_owed);
        self.arrive();
    }

    /// Whether the user's choice of the target is still on its way to the
    /// centre, its arrival yet to be told.
    pub(super) fn arrival_owed(&self) -> bool {
        self.imp().arrival_owed.get()
    }

    /// Glides to `album`, for the list the stage follows.
    pub(super) fn follow(&self, album: usize) {
        self.move_to(album, Mover::List);
    }

    /// Glides to `album`, the user's choice.
    pub(super) fn choose(&self, album: usize) {
        self.move_to(album, Mover::User);
    }

    /// Plays `album`, as when its cover is double-clicked.
    pub(super) fn activate(&self, album: usize) {
        let count = self.imp().covers.borrow().len();
        if album >= count {
            return;
        }
        if let Some(activated) = self.imp().activated.get() {
            activated(album);
        }
    }

    fn move_to(&self, album: usize, mover: Mover) {
        let imp = self.imp();
        imp.clicked_album.set(None);
        let count = imp.covers.borrow().len();
        if count == 0 {
            return;
        }
        let album = album.min(count - 1);
        // The list overrides a choice still on its way, even to pick
        // another row of the same album.
        if mover == Mover::List {
            imp.arrival_owed.set(false);
        }
        if imp.target.replace(album) == album {
            return;
        }
        imp.detail.replace(None);
        imp.arrival_owed.set(mover == Mover::User);
        self.announce(album);
        self.glide();
    }

    fn announce(&self, album: usize) {
        if let Some(moved) = self.imp().moved.get() {
            moved(album);
        }
    }

    /// Tells of the user's choice once the glide has finished at its target.
    fn arrive(&self) {
        let imp = self.imp();
        if imp.arrival_owed.replace(false)
            && let Some(arrived) = imp.arrived.get()
        {
            arrived(imp.target.get());
        }
    }

    /// Glides toward the target, frame by frame; or, with animations off
    /// or nothing on screen to animate, goes there at once.
    fn glide(&self) {
        let imp = self.imp();
        if !self.is_mapped() || !self.settings().is_gtk_enable_animations() {
            imp.position.set(imp.target.get() as f64);
            self.settle();
            return;
        }
        if imp.gliding.replace(true) {
            return;
        }
        imp.last_frame_time.set(None);
        self.add_tick_callback(|stage, clock| stage.glide_frame(clock.frame_time()));
    }

    fn glide_frame(&self, frame_time: i64) -> glib::ControlFlow {
        let imp = self.imp();
        let elapsed = imp
            .last_frame_time
            .replace(Some(frame_time))
            .map_or(0.0, |last| (frame_time - last) as f64 / 1_000_000.0)
            .clamp(0.0, LONGEST_FRAME);
        let target = imp.target.get() as f64;
        let position = imp.position.get();
        let closed = 1.0 - (-elapsed / GLIDE_TIME_CONSTANT).exp();
        let next = position + (target - position) * closed;
        if (target - next).abs() < SETTLE_DISTANCE {
            imp.position.set(target);
            imp.gliding.set(false);
            self.settle();
            return glib::ControlFlow::Break;
        }
        imp.position.set(next);
        self.load_near_centre();
        self.queue_draw();
        glib::ControlFlow::Continue
    }

    /// At rest at the target: its covers are loaded, and the centre's
    /// detail texture asked for.
    fn settle(&self) {
        self.arrive();
        self.load_near_centre();
        self.load_detail();
        self.queue_draw();
    }

    fn stage(&self) -> geometry::Stage {
        geometry::Stage {
            width: f64::from(self.width()),
            height: f64::from(self.height()),
        }
    }

    fn placements(&self) -> Vec<Placement> {
        let imp = self.imp();
        geometry::placements(self.stage(), imp.covers.borrow().len(), imp.position.get())
    }

    /// Asks for the tile textures of the covers on the stage, and lets go
    /// of those far from it.
    fn load_near_centre(&self) {
        let imp = self.imp();
        let shown: HashSet<usize> = self
            .placements()
            .iter()
            .map(|placement| placement.index)
            .collect();
        let Some(&first) = shown.iter().min() else {
            return;
        };
        let last = shown.iter().max().copied().unwrap_or(first);
        let margin = shown.len();
        let near = |album: usize| album + margin >= first && album <= last + margin;
        imp.textures.borrow_mut().retain(|album, _| near(*album));
        imp.requested.borrow_mut().retain(|album| near(*album));

        let wanted: Vec<(usize, Option<ArtworkSource>)> = {
            let covers = imp.covers.borrow();
            let textures = imp.textures.borrow();
            let requested = imp.requested.borrow();
            shown
                .iter()
                .filter(|album| !textures.contains_key(album) && !requested.contains(album))
                .map(|&album| (album, covers.get(album).cloned().flatten()))
                .collect()
        };
        let Some(loader) = imp.artwork_loader.get() else {
            return;
        };
        let generation = imp.generation.get();
        for (album, source) in wanted {
            let Some(source) = source else {
                imp.textures.borrow_mut().insert(album, None);
                continue;
            };
            imp.requested.borrow_mut().insert(album);
            let stage = self.downgrade();
            // The answer may come at once, from the loader's cache: no
            // borrow is held across the request.
            loader.request(
                source,
                Box::new(move |artwork| {
                    let Some(stage) = stage.upgrade() else {
                        return;
                    };
                    let imp = stage.imp();
                    if imp.generation.get() != generation
                        || !imp.requested.borrow_mut().remove(&album)
                    {
                        return;
                    }
                    imp.textures
                        .borrow_mut()
                        .insert(album, artwork.tile_texture);
                    stage.queue_draw();
                }),
            );
        }
    }

    /// Asks for the detail texture of the album at rest at the centre.
    fn load_detail(&self) {
        let imp = self.imp();
        let album = imp.target.get();
        let Some(source) = imp.covers.borrow().get(album).cloned().flatten() else {
            return;
        };
        let Some(loader) = imp.artwork_loader.get() else {
            return;
        };
        let generation = imp.generation.get();
        let stage = self.downgrade();
        loader.request_detail(
            source,
            Box::new(move |artwork| {
                let Some(stage) = stage.upgrade() else {
                    return;
                };
                let imp = stage.imp();
                if imp.generation.get() != generation || imp.target.get() != album {
                    return;
                }
                if let Some(texture) = artwork.detail_texture {
                    imp.detail.replace(Some((album, texture)));
                    stage.queue_draw();
                }
            }),
        );
    }

    fn draw(&self, snapshot: &gtk::Snapshot) {
        let stage = self.stage();
        let size = stage.cover_size() as f32;
        if size < 1.0 {
            return;
        }
        let placements = self.placements();
        if placements.is_empty() {
            return;
        }
        let colour = self.color();
        snapshot.save();
        snapshot.translate(&graphene::Point::new(
            (stage.width / 2.0) as f32,
            stage.floor_y() as f32,
        ));

        // The reflections: the covers mirrored across the floor line, which
        // each cover's perspective is centred on, so the mirror is a flat
        // one of the whole stage. It fades out below the line.
        let fade_top = REFLECTION_GAP;
        let fade_height = size * REFLECTION_SHARE;
        snapshot.push_mask(gsk::MaskMode::Alpha);
        snapshot.append_linear_gradient(
            &graphene::Rect::new(
                -(stage.width / 2.0) as f32,
                fade_top,
                stage.width as f32,
                fade_height,
            ),
            &graphene::Point::new(0.0, fade_top),
            &graphene::Point::new(0.0, fade_top + fade_height),
            &[
                gsk::ColorStop::new(0.0, gdk::RGBA::new(0.0, 0.0, 0.0, REFLECTION_OPACITY)),
                gsk::ColorStop::new(1.0, gdk::RGBA::new(0.0, 0.0, 0.0, 0.0)),
            ],
        );
        snapshot.pop();
        snapshot.save();
        snapshot.translate(&graphene::Point::new(0.0, fade_top));
        snapshot.scale(1.0, -1.0);
        self.draw_covers(snapshot, stage, &placements, &colour);
        snapshot.restore();
        snapshot.pop();

        self.draw_covers(snapshot, stage, &placements, &colour);
        snapshot.restore();
    }

    /// Draws the covers `placements` stands, their feet on the origin's
    /// line, each hinged on its near edge so GSK's GPU clip transform never
    /// culls its top under partial redraws.
    fn draw_covers(
        &self,
        snapshot: &gtk::Snapshot,
        stage: geometry::Stage,
        placements: &[Placement],
        colour: &gdk::RGBA,
    ) {
        let imp = self.imp();
        let size = stage.cover_size() as f32;
        let position = imp.position.get();
        let textures = imp.textures.borrow();
        let detail = imp.detail.borrow();
        let mut placeholder: Option<gdk::Texture> = None;
        for placement in placements {
            let at_rest_centre = (placement.index as f64 - position).abs() < 0.5;
            let artwork = detail
                .as_ref()
                .filter(|(album, _)| at_rest_centre && *album == placement.index)
                .map(|(_, texture)| texture)
                .or_else(|| textures.get(&placement.index).and_then(Option::as_ref));
            let texture = match artwork {
                Some(texture) => Some(texture),
                None => {
                    if placeholder.is_none() {
                        placeholder = self.placeholder_texture(*colour);
                    }
                    placeholder.as_ref()
                }
            };
            let Some(texture) = texture else {
                continue;
            };
            let (face_width, face_height) = face_size(artwork, size);
            let hinge = placement.hinge_transform(stage, f64::from(face_width));
            let face = face_rect(face_width, face_height, hinge.angle);
            snapshot.save();
            snapshot.translate(&graphene::Point::new(hinge.origin_x as f32, 0.0));
            if (hinge.scale - 1.0).abs() > 1e-6 {
                snapshot.scale(hinge.scale as f32, hinge.scale as f32);
            }
            if let Some(perspective) = hinge.perspective {
                snapshot.perspective(perspective as f32);
                snapshot.rotate_3d(hinge.angle as f32, &graphene::Vec3::y_axis());
            }
            // Plain `append_texture` (GskTextureNode) draws directly under
            // the 3D transform with hardware scissor clipping and automatic
            // mipmapping on downscale. `append_scaled_texture`
            // (GskTextureScaleNode) forces a clipped offscreen render pass
            // per cover in GTK's GPU renderer and stretches the clipped
            // slice across the full cover quad under partial redraws and
            // masked reflections, producing horizontal stripes.
            snapshot.append_texture(texture, &face);
            snapshot.restore();
        }
    }

    /// Rasterizes the placeholder cover (tinted square + centred symbolic
    /// icon) once per `(colour, scale_factor)` so placeholders share the
    /// same `GskTextureNode` path as album covers; a `GskColorNode` inside
    /// a 3D transform clamps its vertices to GSK's shrunk local clip on
    /// partial redraws.
    fn placeholder_texture(&self, colour: gdk::RGBA) -> Option<gdk::Texture> {
        let imp = self.imp();
        let scale = self.scale_factor().max(1);
        if let Some((cached_colour, cached_scale, texture)) = imp.placeholder.borrow().as_ref()
            && *cached_colour == colour
            && *cached_scale == scale
        {
            return Some(texture.clone());
        }
        let side = (PLACEHOLDER_TEXTURE_SIDE * scale) as f32;
        let icon_side = (PLACEHOLDER_TEXTURE_SIDE / 3).max(1);
        let icon = gtk::IconTheme::for_display(&self.display()).lookup_icon(
            ALBUM_COVER_PLACEHOLDER_ICON,
            &[],
            icon_side,
            scale,
            gtk::TextDirection::None,
            gtk::IconLookupFlags::FORCE_SYMBOLIC,
        );
        let snapshot = gtk::Snapshot::new();
        let bounds = graphene::Rect::new(0.0, 0.0, side, side);
        snapshot.append_color(&colour.with_alpha(PLACEHOLDER_FACE_OPACITY), &bounds);
        let icon_px = (icon_side * scale) as f32;
        let inset = (side - icon_px) / 2.0;
        snapshot.save();
        snapshot.translate(&graphene::Point::new(inset, inset));
        icon.snapshot_symbolic(
            &snapshot,
            f64::from(icon_px),
            f64::from(icon_px),
            &[colour.with_alpha(PLACEHOLDER_ICON_OPACITY)],
        );
        snapshot.restore();
        let node = snapshot.to_node()?;
        let renderer = gsk::CairoRenderer::new();
        renderer.realize(None::<&gdk::Surface>).ok()?;
        let texture = renderer.render_texture(&node, Some(&bounds));
        renderer.unrealize();
        imp.placeholder
            .replace(Some((colour, scale, texture.clone())));
        Some(texture)
    }

    fn cover_at(&self, x: f64, y: f64) -> Option<usize> {
        let imp = self.imp();
        let count = imp.covers.borrow().len();
        geometry::cover_at(self.stage(), count, imp.position.get(), x, y)
    }

    /// Handles a primary-button press on the stage: focuses it, resets any
    /// prior click target on the first press, and activates the album hit
    /// by the first click on the second press of a double-click.
    pub(super) fn pointer_pressed(&self, presses: i32) {
        self.grab_focus();
        if presses == 1 {
            self.imp().clicked_album.set(None);
        } else if presses == 2
            && let Some(album) = self.imp().clicked_album.take()
        {
            self.activate(album);
        }
    }

    /// Handles a primary-button release on the stage: on the first click,
    /// flips to the hit cover and remembers it for a following double-click.
    pub(super) fn pointer_released(&self, presses: i32, x: f64, y: f64) {
        if presses != 1 {
            return;
        }
        let album = self.cover_at(x, y);
        if let Some(album) = album {
            self.choose(album);
        }
        self.imp().clicked_album.set(album);
    }

    fn install_input(&self) {
        let click = gtk::GestureClick::new();
        click.set_button(gdk::BUTTON_PRIMARY);
        click.connect_pressed(glib::clone!(
            #[weak(rename_to = stage)]
            self,
            move |_gesture, presses, _x, _y| stage.pointer_pressed(presses)
        ));
        click.connect_released(glib::clone!(
            #[weak(rename_to = stage)]
            self,
            move |_gesture, presses, x, y| stage.pointer_released(presses, x, y)
        ));
        self.add_controller(click);

        let context_click = gtk::GestureClick::new();
        context_click.set_button(gdk::BUTTON_SECONDARY);
        context_click.connect_pressed(glib::clone!(
            #[weak(rename_to = stage)]
            self,
            move |gesture, _presses, x, y| {
                let Some(album) = stage.cover_at(x, y) else {
                    return;
                };
                gesture.set_state(gtk::EventSequenceState::Claimed);
                if let Some(menu_requested) = stage.imp().menu_requested.get() {
                    menu_requested(album, x, y);
                }
            }
        ));
        self.add_controller(context_click);

        let scroll = gtk::EventControllerScroll::new(
            gtk::EventControllerScrollFlags::BOTH_AXES | gtk::EventControllerScrollFlags::DISCRETE,
        );
        scroll.connect_scroll(glib::clone!(
            #[weak(rename_to = stage)]
            self,
            #[upgrade_or]
            glib::Propagation::Proceed,
            move |_controller, dx, dy| {
                let steps = (dx + dy).round() as isize;
                if steps != 0 {
                    stage.choose(stage.target().saturating_add_signed(steps));
                }
                glib::Propagation::Stop
            }
        ));
        self.add_controller(scroll);

        let keys = gtk::EventControllerKey::new();
        keys.connect_key_pressed(glib::clone!(
            #[weak(rename_to = stage)]
            self,
            #[upgrade_or]
            glib::Propagation::Proceed,
            move |_controller, key, _code, modifiers| {
                if !modifiers.is_empty() {
                    return glib::Propagation::Proceed;
                }
                let target = stage.target();
                let last = stage.imp().covers.borrow().len().saturating_sub(1);
                let album = match key {
                    gdk::Key::Left | gdk::Key::KP_Left => target.saturating_sub(1),
                    gdk::Key::Right | gdk::Key::KP_Right => target + 1,
                    gdk::Key::Page_Up | gdk::Key::KP_Page_Up => target.saturating_sub(PAGE_STEP),
                    gdk::Key::Page_Down | gdk::Key::KP_Page_Down => target + PAGE_STEP,
                    gdk::Key::Home | gdk::Key::KP_Home => 0,
                    gdk::Key::End | gdk::Key::KP_End => last,
                    _ => return glib::Propagation::Proceed,
                };
                stage.choose(album);
                glib::Propagation::Stop
            }
        ));
        self.add_controller(keys);
    }
}

/// The drawn size of `texture` inside a square of side `size`, keeping its
/// aspect ratio.
fn face_size(texture: Option<&gdk::Texture>, size: f32) -> (f32, f32) {
    texture.map_or((size, size), |texture| {
        let (width, height) = (texture.width() as f32, texture.height() as f32);
        if width <= 0.0 || height <= 0.0 {
            (size, size)
        } else if width >= height {
            (size, size * height / width)
        } else {
            (size * width / height, size)
        }
    })
}

/// Where a cover face of `(width, height)` draws, standing on the floor
/// line so its reflection meets it, hinged at `x = 0` on its near edge
/// when turned (`angle != 0`) and centred across the origin when flat.
fn face_rect(width: f32, height: f32, angle: f64) -> graphene::Rect {
    let x = if angle > 0.0 {
        0.0
    } else if angle < 0.0 {
        -width
    } else {
        -width / 2.0
    };
    graphene::Rect::new(x, -height, width, height)
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use super::*;

    #[test]
    fn arrived_fires_only_when_the_glide_finishes() {
        crate::test_support::with_gtk(|| {
            let stage = CarouselStage::new(crate::test_support::artwork_loader());
            let arrived = Rc::new(RefCell::new(Vec::new()));
            stage.connect_arrived({
                let arrived = arrived.clone();
                move |album| arrived.borrow_mut().push(album)
            });
            stage.set_covers(vec![None, None, None], 0);

            // Simulate an in-flight glide toward album 1 without relying on a
            // real compositor frame clock.
            let imp = stage.imp();
            imp.target.set(1);
            imp.position.set(0.0);
            imp.gliding.set(true);
            imp.arrival_owed.set(true);
            imp.last_frame_time.set(Some(0));

            // After 90 ms the cover is ~63% of the way (distance < 0.5 from
            // target), still gliding: `arrived` must NOT fire yet.
            assert_eq!(stage.glide_frame(90_000), glib::ControlFlow::Continue);
            assert!(
                (1.0 - imp.position.get()).abs() < 0.5,
                "position passed the old 0.5 midpoint"
            );
            assert!(imp.gliding.get());
            assert!(stage.arrival_owed());
            assert!(
                arrived.borrow().is_empty(),
                "mid-glide frames must not select the table row"
            );

            // Step frames until the glide settles.
            let mut time = 90_000;
            while stage.glide_frame(time + 16_667) == glib::ControlFlow::Continue {
                time += 16_667;
                assert!(
                    arrived.borrow().is_empty(),
                    "arrived must stay silent while gliding"
                );
            }
            assert!(!imp.gliding.get());
            assert!(!stage.arrival_owed());
            assert_eq!(*arrived.borrow(), vec![1]);
        });
    }
}
