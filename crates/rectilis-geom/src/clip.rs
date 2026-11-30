// SPDX-License-Identifier: MIT OR Apache-2.0
//! Clipping a polygon to a rectangle.

use crate::polygon::area2;
use crate::{Point, Rect};

#[derive(Clone, Copy)]
enum Edge {
    MinX(i64),
    MaxX(i64),
    MinY(i64),
    MaxY(i64),
}

impl Edge {
    fn inside(self, p: Point) -> bool {
        match self {
            Edge::MinX(c) => p.x >= c,
            Edge::MaxX(c) => p.x <= c,
            Edge::MinY(c) => p.y >= c,
            Edge::MaxY(c) => p.y <= c,
        }
    }

    /// Where the segment `a`-`b`, which has one end strictly inside and one strictly outside,
    /// crosses the edge line.
    fn cross(self, a: Point, b: Point) -> Point {
        match self {
            Edge::MinX(c) | Edge::MaxX(c) => Point::new(c, along(a.x, b.x, a.y, b.y, c)),
            Edge::MinY(c) | Edge::MaxY(c) => Point::new(along(a.y, b.y, a.x, b.x, c), c),
        }
    }
}

/// The coordinate on the other axis where the segment from `(a0, a1)` to `(b0, b1)` meets
/// `axis0 = c`, as the exact rational `a1 + (b1 - a1)(c - a0) / (b0 - a0)` rounded half away
/// from zero. Requires `a0 != b0`.
fn along(a0: i64, b0: i64, a1: i64, b1: i64, c: i64) -> i64 {
    let (den, dy, dc) = (
        i128::from(b0) - i128::from(a0),
        i128::from(b1) - i128::from(a1),
        i128::from(c) - i128::from(a0),
    );
    // Work in magnitudes: |dy| * |dc| is below 2^128, so it fits u128 where i128 could overflow.
    let m = dy.unsigned_abs() * dc.unsigned_abs();
    let d = den.unsigned_abs();
    let (q, r) = (m / d, m % d);
    let negative = (dy < 0) ^ (dc < 0) ^ (den < 0);
    // Floor of the signed offset, and the remaining fraction r / d in [0, 1).
    let (offset, r) = match (negative, r) {
        (false, _) => (q as i128, r),
        (true, 0) => (-(q as i128), 0),
        (true, _) => (-(q as i128) - 1, d - r),
    };
    let base = i128::from(a1) + offset;
    // Ties go away from zero.
    let up = 2 * r > d || (2 * r == d && base >= 0);
    (base + i128::from(up)) as i64
}

/// Sutherland-Hodgman clipping of the closed ring `points` against the four edges of `rect`
/// (edges inclusive, so a vertex on an edge is kept). Intersections are computed in `i128`
/// rational arithmetic and rounded half away from zero. Consecutive duplicates and a repeated
/// closing point are removed. Returns `None` when fewer than three distinct points remain or the
/// result has zero area.
///
/// A concave input may yield zero-width bridges along the box edge; the result is area-correct.
pub fn clip_polygon_to_rect(points: &[Point], rect: &Rect) -> Option<Vec<Point>> {
    let mut ring = points.to_vec();
    for edge in [
        Edge::MinX(rect.min.x),
        Edge::MaxX(rect.max.x),
        Edge::MinY(rect.min.y),
        Edge::MaxY(rect.max.y),
    ] {
        ring = clip_edge(&ring, edge);
        if ring.is_empty() {
            return None;
        }
    }
    dedup_ring(&mut ring);
    (ring.len() >= 3 && area2(&ring) != 0).then_some(ring)
}

fn clip_edge(ring: &[Point], edge: Edge) -> Vec<Point> {
    let mut out = Vec::with_capacity(ring.len() + 2);
    let Some(&last) = ring.last() else {
        return out;
    };
    let mut prev = last;
    for &cur in ring {
        match (edge.inside(prev), edge.inside(cur)) {
            (true, true) => out.push(cur),
            (false, true) => {
                out.push(edge.cross(prev, cur));
                out.push(cur);
            }
            (true, false) => out.push(edge.cross(prev, cur)),
            (false, false) => {}
        }
        prev = cur;
    }
    out
}

fn dedup_ring(ring: &mut Vec<Point>) {
    ring.dedup();
    while ring.len() > 1 && ring.first() == ring.last() {
        ring.pop();
    }
}
