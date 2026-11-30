// SPDX-License-Identifier: MIT OR Apache-2.0
use std::cmp::Ordering;

use crate::{Point, Rect, Transform};

/// A closed polygon. The closing edge is implicit: `points` has no repeated closing point.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Polygon {
    /// The vertices in order, with no repeated closing point.
    pub points: Vec<Point>,
}

impl Polygon {
    /// A copy with every vertex transformed.
    pub fn transformed(&self, t: &Transform) -> Polygon {
        Polygon {
            points: self.points.iter().map(|&p| t.apply(p)).collect(),
        }
    }

    /// The bounding rectangle, or `None` for a polygon with no points.
    pub fn bbox(&self) -> Option<Rect> {
        Rect::bounding(self.points.iter().copied())
    }

    /// Twice the signed area (positive for counter-clockwise), by the shoelace formula.
    /// Exact whenever the true value fits `i128`, whatever the vertex order; otherwise it clamps
    /// to `i128::MIN` or `i128::MAX` (reachable only with coordinates beyond roughly `2^62`).
    pub fn area2(&self) -> i128 {
        area2(&self.points)
    }

    /// The sum of `|dx| + |dy|` over every edge including the closing one: an upper bound on the
    /// perimeter, exact for axis-aligned edges.
    pub fn perimeter2(&self) -> u128 {
        let n = self.points.len();
        (0..n)
            .map(|i| {
                let (a, b) = (self.points[i], self.points[(i + 1) % n]);
                u128::from(a.x.abs_diff(b.x)) + u128::from(a.y.abs_diff(b.y))
            })
            .sum()
    }

    /// Whether `p` is inside the polygon or on its outline.
    ///
    /// The inside is taken by the even-odd rule, the one drawing and the boolean operations use:
    /// a point is inside when a ray from it crosses the outline an odd number of times, so a ring
    /// wound twice round a square encloses nothing. Exact for every coordinate.
    pub fn contains(&self, p: Point) -> bool {
        ring_contains(&self.points, p)
    }

    /// The rectangle if the polygon is exactly four distinct vertices forming an axis-aligned
    /// rectangle in either winding, with or without a repeated closing point.
    pub fn as_axis_aligned_rect(&self) -> Option<Rect> {
        let mut pts = self.points.as_slice();
        if pts.len() == 5 && pts[0] == pts[4] {
            pts = &pts[..4];
        }
        if pts.len() != 4 {
            return None;
        }
        for i in 0..4 {
            let (a, b) = (pts[i], pts[(i + 1) % 4]);
            // Each edge is axis-aligned and non-degenerate, and edges alternate direction.
            if (a.x == b.x) == (a.y == b.y) {
                return None;
            }
            if (a.x == b.x) == (pts[(i + 1) % 4].x == pts[(i + 2) % 4].x) {
                return None;
            }
        }
        Rect::bounding(pts.iter().copied())
    }
}

/// Twice the signed area of the closed ring `points`; see [`Polygon::area2`].
pub(crate) fn area2(points: &[Point]) -> i128 {
    let n = points.len();
    // The sum is tracked as `wraps * 2^128 + acc`, so it is exact whatever the order of terms.
    let mut acc = 0i128;
    let mut wraps = 0i32;
    for i in 0..n {
        let (a, b) = (points[i], points[(i + 1) % n]);
        // Each product is at most 2^126 in magnitude, so their difference fits i128.
        let cross = i128::from(a.x) * i128::from(b.y) - i128::from(b.x) * i128::from(a.y);
        let (sum, overflowed) = acc.overflowing_add(cross);
        if overflowed {
            wraps += if cross > 0 { 1 } else { -1 };
        }
        acc = sum;
    }
    // One wrap alone puts the true value at least 2^127 away from zero, outside i128.
    match wraps {
        0 => acc,
        w if w > 0 => i128::MAX,
        _ => i128::MIN,
    }
}

/// Whether `p` is inside the closed ring `points` or on its outline; see [`Polygon::contains`].
pub fn ring_contains(points: &[Point], p: Point) -> bool {
    let n = points.len();
    let mut inside = false;
    for i in 0..n {
        let (a, b) = (points[i], points[(i + 1) % n]);
        let side = turn(a, b, p);
        let within = |u: i64, v: i64, w: i64| u.min(v) <= w && w <= u.max(v);
        if side == Ordering::Equal && within(a.x, b.x, p.x) && within(a.y, b.y, p.y) {
            return true;
        }
        // An edge that crosses the height of `p` going up crosses the ray to the right of `p`
        // when `p` is on its left, and one going down when `p` is on its right.
        let crosses = if a.y <= p.y {
            b.y > p.y && side == Ordering::Greater
        } else {
            b.y <= p.y && side == Ordering::Less
        };
        inside ^= crosses;
    }
    inside
}

/// The sign of the cross product `(b - a) x (p - a)`: exact in `i128`, and in `f64` only past it.
fn turn(a: Point, b: Point, p: Point) -> Ordering {
    let (ax, ay) = (i128::from(a.x), i128::from(a.y));
    let (ux, uy) = (i128::from(b.x) - ax, i128::from(b.y) - ay);
    let (vx, vy) = (i128::from(p.x) - ax, i128::from(p.y) - ay);
    match (ux.checked_mul(vy), vx.checked_mul(uy)) {
        (Some(l), Some(r)) => l.cmp(&r),
        _ => {
            let c = ux as f64 * vy as f64 - vx as f64 * uy as f64;
            c.partial_cmp(&0.0).unwrap_or(Ordering::Equal)
        }
    }
}
