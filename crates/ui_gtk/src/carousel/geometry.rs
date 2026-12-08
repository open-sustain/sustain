// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! Where Carousel stands its covers.
//!
//! The cover at the centre faces the viewer, standing forward of the
//! others, so it shows taller than the stacks' near edges. The others
//! stand in two stacks either side of it, set back and turned on their
//! vertical axis so their inner edges come forward, each close behind the
//! next. A cover moving to the centre turns and comes forward by its
//! distance from it,
//! so the stage moves continuously from one album to the next as the
//! position, a fraction while moving, goes.
//!
//! The covers stand on a floor line, their feet level. Each is seen in its
//! own perspective, centred on its near edge: every cover of a stack shows
//! the same shape wherever it stands, its top edge slanting while its foot
//! stays on the line, and the stage mirrored across the line is the
//! covers' reflection.
//!
//! A cover is drawn hinged on that near edge (see [`HingeTransform`]): the
//! edge stands where the cover's placement puts it, scaled to its height,
//! and the rest of the cover turns away behind it. No point of a cover
//! comes toward the viewer, which GTK's GPU renderer needs: it clips a
//! partial redraw of a 3D-transformed node as if the node lay flat, and
//! would cut off whatever comes forward of that plane.
//!
//! Lengths are in the stage's logical pixels; `x` runs right from the
//! stage's centre line, `y` down from the floor line, `z` toward the
//! viewer.

/// The share of the stage's height a cover's side takes; the reflections,
/// and the centre album's title and artist over them, take the room below
/// the floor line.
const COVER_SHARE: f64 = 0.665;
/// The share of the stage's height above the covers, room for the centre
/// cover standing forward.
const TOP_MARGIN_SHARE: f64 = 0.115;
/// How far forward the centre cover stands, in cover sides: it shows a
/// ninth taller than a cover at rest on the centre line would.
const CENTRE_FORWARD: f64 = 0.4;
/// How far from the centre line the first cover of a stack stands, in
/// cover sides: clear of the centre cover.
const STACK_GAP: f64 = 0.85;
/// How far apart the covers of a stack stand, in cover sides.
const STACK_SPACING: f64 = 0.16;
/// How far back a stack stands, in cover sides.
const STACK_DEPTH: f64 = 0.28;
/// How far a stacked cover is turned, in degrees.
const STACK_ANGLE: f64 = 68.0;
/// The distance of the viewer, in cover sides: closer deepens the
/// perspective.
const VIEWER_DISTANCE: f64 = 4.0;

/// The stage the covers stand on, by its size.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Stage {
    pub(super) width: f64,
    pub(super) height: f64,
}

impl Stage {
    /// The side of a cover.
    pub(super) fn cover_size(self) -> f64 {
        (self.height * COVER_SHARE).max(0.0)
    }

    /// How far down the stage the floor line runs, the covers' feet on
    /// it.
    pub(super) fn floor_y(self) -> f64 {
        self.height * TOP_MARGIN_SHARE + self.cover_size()
    }

    /// The distance of the viewer, for GSK's perspective.
    pub(super) fn viewer_distance(self) -> f64 {
        self.cover_size() * VIEWER_DISTANCE
    }

    /// The point of the stage the viewer looks at: the centre cover's
    /// foot.
    fn centre(self) -> (f64, f64) {
        (self.width / 2.0, self.floor_y())
    }

    /// How many covers either side of the centre can show: enough to run
    /// a stack past the stage's edge.
    fn reach(self) -> usize {
        let size = self.cover_size();
        if size <= 0.0 {
            return 0;
        }
        let past_gap = (self.width / 2.0 - STACK_GAP * size).max(0.0);
        (past_gap / (STACK_SPACING * size)).ceil() as usize + 2
    }
}

/// Where one cover stands.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Placement {
    pub(super) index: usize,
    /// Across from the centre line, where the cover's foot stands.
    pub(super) x: f64,
    /// Toward the viewer: positive at the centre, negative in the stacks.
    pub(super) z: f64,
    /// The turn about the cover's vertical axis, in degrees, as GSK turns
    /// it: positive brings its left edge forward.
    pub(super) angle: f64,
}

/// How [`Placement`] is drawn on the stage without tripping GTK's 3D
/// clip-transform culling: a turned cover is hinged on its near edge at
/// `z = 0` and rotated backward (`z <= 0` everywhere), scaled in 2D to
/// match its near-edge perspective height, while a flat cover is plain 2D.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct HingeTransform {
    /// Horizontal offset from the stage's centre line to the cover's hinge
    /// edge (or its centre when `angle == 0`).
    pub(super) origin_x: f64,
    /// Uniform 2D scale at the hinge edge.
    pub(super) scale: f64,
    /// Perspective distance from the hinge plane (`z = 0`), or `None` when
    /// the cover faces the viewer flat (`angle == 0`).
    pub(super) perspective: Option<f64>,
    /// Rotation around the hinge's vertical axis, in degrees.
    pub(super) angle: f64,
}

impl Placement {
    /// The near-edge hinged transform for a cover face of logical `width`
    /// on `stage`.
    ///
    /// Rotating a cover about its centre puts its near edge at `z > 0`
    /// while GSK's GPU renderer transforms 2D partial-redraw clips at
    /// `z = 0`, which causes top damage bands above the unprojected cover
    /// height to miss the cover's local bounds and cull its top. Hinging
    /// on the near edge keeps every point of the cover at `z <= 0`
    /// (`w >= 1`) with zero `translate_3d`, so any screen clip that touches
    /// the cover projects strictly inside the cover's local rectangle.
    pub(super) fn hinge_transform(self, stage: Stage, width: f64) -> HingeTransform {
        let vd = stage.viewer_distance();
        if self.angle == 0.0 || width <= 0.0 || vd <= 0.0 {
            let scale = if vd > self.z { vd / (vd - self.z) } else { 1.0 };
            return HingeTransform {
                origin_x: self.x,
                scale,
                perspective: None,
                angle: 0.0,
            };
        }
        let (sin, cos) = self.angle.to_radians().sin_cos();
        // Near edge is the left edge (-1) when turned right (angle > 0),
        // and the right edge (+1) when turned left (angle < 0).
        let near_edge = -self.angle.signum();
        let z_near = self.z - near_edge * (width / 2.0) * sin;
        let d_prime = vd - z_near;
        let scale = vd / d_prime;
        let origin_x = self.x + near_edge * (width / 2.0) * cos * scale;
        HingeTransform {
            origin_x,
            scale,
            perspective: Some(d_prime),
            angle: self.angle,
        }
    }

    /// Where the cover's edge `edge` (-1 its left, 1 its right) shows on
    /// the stage: its distance across from the centre line, and the height
    /// it rises to above the floor, matching [`Self::hinge_transform`].
    fn projected_edge(self, stage: Stage, edge: f64) -> (f64, f64) {
        let size = stage.cover_size();
        let hinge = self.hinge_transform(stage, size);
        let Some(d_prime) = hinge.perspective else {
            return (
                hinge.origin_x + edge * (size / 2.0) * hinge.scale,
                size * hinge.scale,
            );
        };
        let near_edge = -self.angle.signum();
        if (edge - near_edge).abs() < 1e-9 {
            return (hinge.origin_x, size * hinge.scale);
        }
        let (sin, cos) = self.angle.to_radians().sin_cos();
        // Far edge sits `size` away from the hinge along the cover's face.
        let local_x = -near_edge * size;
        let z = -local_x * sin;
        let w = 1.0 - z / d_prime;
        let scale = hinge.scale / w;
        (hinge.origin_x + local_x * cos * scale, size * scale)
    }
}

/// The covers of `count` that show with `position` at the centre, back to
/// front: each drawn over the ones before it.
pub(super) fn placements(stage: Stage, count: usize, position: f64) -> Vec<Placement> {
    if count == 0 {
        return Vec::new();
    }
    let size = stage.cover_size();
    let reach = stage.reach() as f64;
    let first = (position - reach).ceil().max(0.0) as usize;
    let last = ((position + reach).floor().max(0.0) as usize).min(count - 1);
    let mut placements: Vec<Placement> = (first..=last)
        .map(|index| {
            let offset = index as f64 - position;
            let side = offset.signum();
            let turned = offset.abs().min(1.0);
            let stacked = (offset.abs() - 1.0).max(0.0);
            Placement {
                index,
                x: side * size * (STACK_GAP * turned + STACK_SPACING * stacked),
                z: size * (CENTRE_FORWARD * (1.0 - turned) - STACK_DEPTH * turned),
                angle: side * STACK_ANGLE * turned,
            }
        })
        .collect();
    placements.sort_by(|left, right| {
        let distance = |placement: &Placement| (placement.index as f64 - position).abs();
        distance(right).total_cmp(&distance(left))
    });
    placements
}

/// The cover the stage's point (`x`, `y`) falls on, if any: the frontmost
/// there.
pub(super) fn cover_at(stage: Stage, count: usize, position: f64, x: f64, y: f64) -> Option<usize> {
    let (centre_x, floor_y) = stage.centre();
    // How far across from the centre line, and how high above the floor.
    let (x, rise) = (x - centre_x, floor_y - y);
    if rise < 0.0 {
        return None;
    }
    placements(stage, count, position)
        .into_iter()
        .rev()
        .find(|placement| {
            let (left, left_height) = placement.projected_edge(stage, -1.0);
            let (right, right_height) = placement.projected_edge(stage, 1.0);
            if right <= left || x < left || x > right {
                return false;
            }
            let across = (x - left) / (right - left);
            rise <= left_height + (right_height - left_height) * across
        })
        .map(|placement| placement.index)
}

#[cfg(test)]
mod tests {
    use super::*;

    const STAGE: Stage = Stage {
        width: 1000.0,
        height: 300.0,
    };

    fn indices(placements: &[Placement]) -> Vec<usize> {
        placements.iter().map(|placement| placement.index).collect()
    }

    #[test]
    fn the_centre_cover_faces_the_viewer_and_is_drawn_last() {
        let placements = placements(STAGE, 5, 2.0);

        assert_eq!(indices(&placements).last(), Some(&2));
        let centre = placements.last().expect("a centre cover");
        assert_eq!((centre.x, centre.angle), (0.0, 0.0));
        assert!(centre.z > 0.0, "the centre cover stands forward");
        let left = placements.iter().find(|placement| placement.index == 1);
        let right = placements.iter().find(|placement| placement.index == 3);
        let (left, right) = (left.expect("a left cover"), right.expect("a right cover"));
        assert!(left.x < 0.0 && right.x > 0.0);
        assert!(left.z < 0.0 && right.z < 0.0);
        // Each stack turns its inner edges forward.
        assert!(left.angle < 0.0 && right.angle > 0.0);
    }

    #[test]
    fn the_centre_cover_shows_taller_than_the_stacks_near_edges() {
        let placements = placements(STAGE, 3, 1.0);
        let placed = |index| {
            *placements
                .iter()
                .find(|placement| placement.index == index)
                .expect("a placed cover")
        };
        let (_, centre_height) = placed(1).projected_edge(STAGE, 1.0);
        // The right stack's near edge is its left.
        let (_, near_edge_height) = placed(2).projected_edge(STAGE, -1.0);

        assert!(centre_height > near_edge_height);
        // And it still fits the stage, above the floor line.
        assert!(centre_height <= STAGE.floor_y());
    }

    #[test]
    fn covers_are_drawn_from_the_farthest_in() {
        let placements = placements(STAGE, 7, 3.0);
        let distances: Vec<usize> = placements
            .iter()
            .map(|placement| placement.index.abs_diff(3))
            .collect();

        assert!(distances.windows(2).all(|pair| pair[0] >= pair[1]));
    }

    #[test]
    fn between_two_albums_each_cover_stands_part_way() {
        let settled = placements(STAGE, 2, 0.0);
        let halfway = placements(STAGE, 2, 0.5);
        let second = |placements: &[Placement]| {
            *placements
                .iter()
                .find(|placement| placement.index == 1)
                .expect("the second cover")
        };

        let (from, between) = (second(&settled), second(&halfway));
        assert!(between.x > 0.0 && between.x < from.x);
        assert!(between.angle > 0.0 && between.angle < from.angle);
    }

    #[test]
    fn only_the_covers_near_the_centre_are_placed() {
        let around = placements(STAGE, 10_000, 5_000.0);

        assert!(around.len() < 40);
        assert!(indices(&around).contains(&5_000));
        assert!(placements(STAGE, 0, 0.0).is_empty());
    }

    #[test]
    fn a_stack_runs_unbroken_its_covers_all_alike() {
        let spans: Vec<(f64, f64)> = placements(STAGE, 40, 0.0)
            .into_iter()
            .filter(|placement| placement.index >= 1)
            .map(|placement| {
                (
                    placement.projected_edge(STAGE, -1.0).0,
                    placement.projected_edge(STAGE, 1.0).0,
                )
            })
            .collect();
        let mut by_left = spans.clone();
        by_left.sort_by(|left, right| left.0.total_cmp(&right.0));
        let width = by_left[0].1 - by_left[0].0;

        for pair in by_left.windows(2) {
            assert!(pair[1].0 < pair[0].1, "each cover overlaps the next");
            assert!(((pair[1].1 - pair[1].0) - width).abs() < 1e-6);
        }
    }

    #[test]
    fn a_point_falls_on_the_frontmost_cover_there() {
        let (centre_x, floor_y) = STAGE.centre();
        let size = STAGE.cover_size();
        let centre_y = floor_y - size / 2.0;

        assert_eq!(cover_at(STAGE, 9, 4.0, centre_x, centre_y), Some(4));
        // Right of the centre cover, the first of the right stack.
        assert_eq!(
            cover_at(STAGE, 9, 4.0, centre_x + 0.7 * size, centre_y),
            Some(5)
        );
        assert_eq!(
            cover_at(STAGE, 9, 4.0, centre_x - 0.7 * size, centre_y),
            Some(3)
        );
        // Above every cover, and on their reflections.
        assert_eq!(cover_at(STAGE, 9, 4.0, centre_x, 1.0), None);
        assert_eq!(cover_at(STAGE, 9, 4.0, centre_x, floor_y + 10.0), None);
    }

    #[test]
    fn hinge_transform_stays_behind_the_hinge_plane_and_is_symmetric() {
        let size = STAGE.cover_size();
        let placed = placements(STAGE, 7, 3.0);
        let centre = placed.iter().find(|p| p.index == 3).expect("centre");
        let left = placed.iter().find(|p| p.index == 2).expect("left");
        let right = placed.iter().find(|p| p.index == 4).expect("right");

        let h_centre = centre.hinge_transform(STAGE, size);
        assert_eq!(h_centre.perspective, None);
        assert_eq!(h_centre.angle, 0.0);
        assert!(h_centre.scale > 1.0);
        assert_eq!(h_centre.origin_x, 0.0);

        let h_left = left.hinge_transform(STAGE, size);
        let h_right = right.hinge_transform(STAGE, size);
        assert!((h_left.origin_x + h_right.origin_x).abs() < 1e-9);
        assert!((h_left.scale - h_right.scale).abs() < 1e-9);
        assert_eq!(h_left.perspective, h_right.perspective);
        assert!((h_left.angle + h_right.angle).abs() < 1e-9);

        // Every turned cover has a positive perspective distance and its far
        // edge rotates behind the hinge plane (z <= 0), keeping w >= 1 across
        // the entire face.
        for placement in placed.iter().filter(|p| p.angle != 0.0) {
            let hinge = placement.hinge_transform(STAGE, size);
            let d_prime = hinge.perspective.expect("turned cover has perspective");
            assert!(d_prime > 0.0);
            let far_x = if hinge.angle > 0.0 { size } else { -size };
            let far_z = -far_x * hinge.angle.to_radians().sin();
            assert!(far_z < 0.0, "far edge sits behind z = 0: {far_z}");
            assert!(1.0 - far_z / d_prime > 1.0);
        }
    }

    #[test]
    fn hinge_transform_is_continuous_across_centre_for_portrait_faces() {
        let width = STAGE.cover_size() * 0.6;
        let project_edges = |placement: Placement| {
            let hinge = placement.hinge_transform(STAGE, width);
            let Some(d_prime) = hinge.perspective else {
                let half = (width / 2.0) * hinge.scale;
                return (hinge.origin_x - half, hinge.origin_x + half);
            };
            let (sin, cos) = hinge.angle.to_radians().sin_cos();
            let (left_x, right_x) = if hinge.angle > 0.0 {
                (0.0, width)
            } else {
                (-width, 0.0)
            };
            let project = |local_x: f64| {
                let w = 1.0 + local_x * sin / d_prime;
                hinge.origin_x + local_x * cos * (hinge.scale / w)
            };
            (project(left_x), project(right_x))
        };

        let at_centre = Placement {
            index: 0,
            x: 0.0,
            z: 0.0,
            angle: 0.0,
        };
        let slightly_right = Placement {
            index: 0,
            x: 0.0,
            z: 0.0,
            angle: 1e-4,
        };
        let slightly_left = Placement {
            index: 0,
            x: 0.0,
            z: 0.0,
            angle: -1e-4,
        };
        let (c_left, c_right) = project_edges(at_centre);
        let (r_left, r_right) = project_edges(slightly_right);
        let (l_left, l_right) = project_edges(slightly_left);

        assert!((r_left - c_left).abs() < 1e-3);
        assert!((r_right - c_right).abs() < 1e-3);
        assert!((l_left - c_left).abs() < 1e-3);
        assert!((l_right - c_right).abs() < 1e-3);
    }
}
