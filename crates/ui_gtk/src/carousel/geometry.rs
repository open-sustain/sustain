// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! Where Carousel stands its covers.
//!
//! The cover at the centre faces the viewer. The others stand in two
//! stacks either side of it, set back and turned on their vertical axis
//! so their inner edges come forward, each close behind the next. A cover
//! moving to the centre turns and comes forward by its distance from it,
//! so the stage moves continuously from one album to the next as the
//! position, a fraction while moving, goes.
//!
//! The covers stand on a floor line, their feet level. Each is seen in its
//! own perspective, centred on its foot: every cover of a stack shows the
//! same shape wherever it stands, its top edge slanting while its foot
//! stays on the line, and the stage mirrored across the line is the
//! covers' reflection.
//!
//! Lengths are in the stage's logical pixels; `x` runs right from the
//! stage's centre line, `y` down from the floor line, `z` toward the
//! viewer, the way GSK draws a cover moved across the stage, then pushed
//! back and turned under its perspective.

/// The share of the stage's height a cover's side takes; the reflections
/// take the room below the floor line.
const COVER_SHARE: f64 = 0.64;
/// The share of the stage's height above the covers.
const TOP_MARGIN_SHARE: f64 = 0.07;
/// How far from the centre line the first cover of a stack stands, in
/// cover sides: clear of the centre cover.
const STACK_GAP: f64 = 0.8;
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
    /// Toward the viewer: zero at the centre, negative behind it.
    pub(super) z: f64,
    /// The turn about the cover's vertical axis, in degrees, as GSK turns
    /// it: positive brings its left edge forward.
    pub(super) angle: f64,
}

impl Placement {
    /// Where the cover's edge `edge` (-1 its left, 1 its right) shows on
    /// the stage: its distance across from the centre line, and the height
    /// it rises to above the floor, by the perspective.
    fn projected_edge(self, stage: Stage, edge: f64) -> (f64, f64) {
        let size = stage.cover_size();
        let (sin, cos) = self.angle.to_radians().sin_cos();
        let across = edge * size / 2.0 * cos;
        let z = self.z - edge * size / 2.0 * sin;
        let scale = stage.viewer_distance() / (stage.viewer_distance() - z);
        (self.x + across * scale, size * scale)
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
                z: -size * STACK_DEPTH * turned,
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
        assert_eq!((centre.x, centre.z, centre.angle), (0.0, 0.0, 0.0));
        let left = placements.iter().find(|placement| placement.index == 1);
        let right = placements.iter().find(|placement| placement.index == 3);
        let (left, right) = (left.expect("a left cover"), right.expect("a right cover"));
        assert!(left.x < 0.0 && right.x > 0.0);
        assert!(left.z < 0.0 && right.z < 0.0);
        // Each stack turns its inner edges forward.
        assert!(left.angle < 0.0 && right.angle > 0.0);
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
            cover_at(STAGE, 9, 4.0, centre_x + 0.62 * size, centre_y),
            Some(5)
        );
        assert_eq!(
            cover_at(STAGE, 9, 4.0, centre_x - 0.62 * size, centre_y),
            Some(3)
        );
        // Above every cover, and on their reflections.
        assert_eq!(cover_at(STAGE, 9, 4.0, centre_x, 1.0), None);
        assert_eq!(cover_at(STAGE, 9, 4.0, centre_x, floor_y + 10.0), None);
    }
}
