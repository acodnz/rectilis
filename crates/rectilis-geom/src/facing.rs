// SPDX-License-Identifier: MIT OR Apache-2.0
//! The width or the gap at a point, and the two edges that face each other across it.
//!
//! **The metric is the rules' own.** [`Region::narrower_than`] says a part is narrower than `w`
//! where no `w` by `w` box fits over it, so the width at a place is the side of the widest
//! axis-aligned square that lies in the region and covers it. [`Region::width_at`] returns that
//! side, and [`Region::gap_at`] the same on what the region does not cover, which is what
//! [`Region::gaps_narrower_than`] measures. A width of `d` is therefore exactly: the place lies in
//! `narrower_than(d + 1)` and not in `narrower_than(d)`.
//!
//! **A place is a unit cell.** A region is an area, and a point with integer coordinates sits on
//! the edges of the cells around it, so a point names the unit square up and right of it: from
//! `at` to `at + (1, 1)`. A point on a shape's left or bottom edge is inside it; one on its right
//! or top edge is outside.
//!
//! **How it is found, independently of the rules.** The rules erode and dilate a whole region.
//! This searches the positions a square can take instead: a square of side `s` with its lower
//! left corner at `q` covers the cell and stays clear of an obstacle exactly when `q` lies in a
//! box round the cell and outside one box per obstacle, so whether side `s` fits is whether the
//! obstacles' boxes leave a whole-number `q` uncovered. A square that fits has every smaller one
//! inside it, so the widest is found by bisection.
//!
//! **The facing edges.** A widest square cannot grow towards any corner, so on one axis it touches
//! the boundary on both sides, at least at a corner. The two edges reported are the boundary's
//! straight runs on those two sides, each as long as the boundary runs along that line, cut to the
//! box measured in.
use crate::boolean::{complement, rect_poly};
use crate::{BoolOp, Point, Polygon, Rect, Region, boolean};

/// A search was stopped by its caller before it finished.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stopped;

/// The widest square at a point and the two edges facing each other across it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Facing {
    /// The width or the gap: the side of the widest square, in database units.
    pub distance: u64,
    /// One widest square, `distance` on a side; among them the one with the smallest corner, `x`
    /// first.
    pub square: Rect,
    /// The edge on the square's left or bottom side, its lower end first.
    pub first: [Point; 2],
    /// The edge on the square's right or top side, its lower end first, `distance` from the first.
    pub second: [Point; 2],
}

impl Region {
    /// The width at the unit cell up and right of `at`, measured inside `within`, or `None` when
    /// that cell is not in the region or not in `within`. The width is the side of the widest
    /// axis-aligned square that lies in the region and covers the cell, the metric
    /// [`Region::narrower_than`] tests: a width of `d` means the cell is in `narrower_than(d + 1)`
    /// and not in `narrower_than(d)`.
    ///
    /// Only what lies inside `within` is known, so its edges count as the region's edges.
    pub fn width_at(&self, at: Point, within: Rect) -> Option<Facing> {
        self.width_at_or_stop(at, within, &mut || false)
            .ok()
            .flatten()
    }

    /// [`width_at`](Region::width_at), asking `stop` between the steps of the search and ending
    /// with [`Stopped`] when it says so.
    pub fn width_at_or_stop(
        &self,
        at: Point,
        within: Rect,
        stop: &mut dyn FnMut() -> bool,
    ) -> Result<Option<Facing>, Stopped> {
        let Some(cell) = unit_cell(at, &within) else {
            return Ok(None);
        };
        if !covers(self.rects(), &cell) {
            return Ok(None);
        }
        let mine: Vec<Polygon> = self
            .clipped(&within)
            .rects()
            .iter()
            .map(rect_poly)
            .collect();
        let outside = complement(&rect_poly(&within), &mine);
        widest(outside.rects(), within, at, stop)
    }

    /// The gap at the unit cell up and right of `at`, measured inside `within`, or `None` when
    /// that cell is in the region or not in `within`.
    ///
    /// Outside any shape a gap is as wide as the world, so `within` is its edge, as it is for
    /// [`gaps_narrower_than`](Region::gaps_narrower_than).
    pub fn gap_at(&self, at: Point, within: Rect) -> Option<Facing> {
        self.gap_at_or_stop(at, within, &mut || false)
            .ok()
            .flatten()
    }

    /// [`gap_at`](Region::gap_at), asking `stop` between the steps of the search and ending with
    /// [`Stopped`] when it says so.
    pub fn gap_at_or_stop(
        &self,
        at: Point,
        within: Rect,
        stop: &mut dyn FnMut() -> bool,
    ) -> Result<Option<Facing>, Stopped> {
        let Some(cell) = unit_cell(at, &within) else {
            return Ok(None);
        };
        if covers(self.rects(), &cell) {
            return Ok(None);
        }
        widest(self.clipped(&within).rects(), within, at, stop)
    }
}

/// The cell from `at` to `at + (1, 1)`, when it lies in `within`.
fn unit_cell(at: Point, within: &Rect) -> Option<Rect> {
    let cell = Rect {
        min: at,
        max: Point::new(at.x.checked_add(1)?, at.y.checked_add(1)?),
    };
    let inside = within.min.x <= cell.min.x
        && cell.max.x <= within.max.x
        && within.min.y <= cell.min.y
        && cell.max.y <= within.max.y;
    inside.then_some(cell)
}

/// Whether one of `rects` holds `cell`. The rectangles have whole-number corners and do not
/// overlap, so a unit cell is in one of them or meets none of them in area.
fn covers(rects: &[Rect], cell: &Rect) -> bool {
    rects.iter().any(|r| {
        r.min.x <= cell.min.x
            && cell.max.x <= r.max.x
            && r.min.y <= cell.min.y
            && cell.max.y <= r.max.y
    })
}

/// The widest square in `within` that covers the cell at `at` and meets none of `obstacles` in
/// area, with the edges that stop it. The cell itself is clear of them. `stop` is asked before
/// each step of the bisection, each of which is a boolean over every obstacle.
fn widest(
    obstacles: &[Rect],
    within: Rect,
    at: Point,
    stop: &mut dyn FnMut() -> bool,
) -> Result<Option<Facing>, Stopped> {
    let room = i128::from(within.max.x) - i128::from(within.min.x);
    let room = room.min(i128::from(within.max.y) - i128::from(within.min.y));
    let Ok(mut hi) = i64::try_from(room) else {
        return Ok(None);
    };
    let mut lo = 1;
    if stop() {
        return Err(Stopped);
    }
    let Some(mut corner) = fits(obstacles, &within, at, 1) else {
        return Ok(None);
    };
    while lo < hi {
        if stop() {
            return Err(Stopped);
        }
        let mid = lo + (hi - lo + 1) / 2;
        match fits(obstacles, &within, at, mid) {
            Some(q) => (lo, corner) = (mid, q),
            None => hi = mid - 1,
        }
    }
    let d = lo;
    let square = Rect {
        min: corner,
        max: Point::new(corner.x + d, corner.y + d),
    };
    let mut walls = obstacles.to_vec();
    walls.extend(walls_round(&within));
    let x = pair(&walls, &square, &within, Axis::X);
    let y = pair(&walls, &square, &within, Axis::Y);
    let (first, second) = match (x, y) {
        (Some(x), Some(y)) => {
            if y.better_than(&x) {
                y.edges
            } else {
                x.edges
            }
        }
        (Some(only), None) | (None, Some(only)) => only.edges,
        (None, None) => return Ok(None),
    };
    Ok(u64::try_from(d).ok().map(|distance| Facing {
        distance,
        square,
        first,
        second,
    }))
}

/// The smallest corner `q` (by `x`, then `y`) of a square of side `s` in `within` that covers the
/// cell at `at` and meets no obstacle in area, or `None` when there is none.
///
/// A whole-number corner `q` is a unit cell from `q` to `q + (1, 1)` in the plane of corners, so
/// the corners allowed and the corners each obstacle rules out are boxes of such cells, and one
/// boolean difference says which are left.
fn fits(obstacles: &[Rect], within: &Rect, at: Point, s: i64) -> Option<Point> {
    let (s, ax, ay) = (i128::from(s), i128::from(at.x), i128::from(at.y));
    let x0 = (ax + 1 - s).max(i128::from(within.min.x));
    let x1 = ax.min(i128::from(within.max.x) - s);
    let y0 = (ay + 1 - s).max(i128::from(within.min.y));
    let y1 = ay.min(i128::from(within.max.y) - s);
    if x0 > x1 || y0 > y1 {
        return None;
    }
    // The cells of the corner plane, one past the last corner allowed: in `i64`, since they lie
    // in `within` and the square's side is no more than its width.
    let cand = [x0, y0, x1 + 1, y1 + 1];
    let narrow = |v: i128| i64::try_from(v).ok();
    let as_rect = |[a, b, c, d]: [i128; 4]| -> Option<Rect> {
        Some(Rect {
            min: Point::new(narrow(a)?, narrow(b)?),
            max: Point::new(narrow(c)?, narrow(d)?),
        })
    };
    // An obstacle from `o.min` to `o.max` meets the square's interior when
    // `o.min - s < q < o.max` on both axes, which for whole numbers is
    // `o.min - s + 1 <= q <= o.max - 1`: the cells from `o.min - s + 1` to `o.max`.
    let ruled_out: Vec<Polygon> = obstacles
        .iter()
        .filter_map(|o| {
            let r = [
                (i128::from(o.min.x) - s + 1).max(cand[0]),
                (i128::from(o.min.y) - s + 1).max(cand[1]),
                i128::from(o.max.x).min(cand[2]),
                i128::from(o.max.y).min(cand[3]),
            ];
            (r[0] < r[2] && r[1] < r[3]).then(|| as_rect(r).map(|r| rect_poly(&r)))?
        })
        .collect();
    let allowed = rect_poly(&as_rect(cand)?);
    let left = boolean(&[allowed], &ruled_out, BoolOp::Not).ok()?;
    left.rects().first().map(|r| r.min)
}

/// Four strips one unit thick just outside `within`, so its edges stop a square like a shape's.
fn walls_round(w: &Rect) -> [Rect; 4] {
    let (x0, y0, x1, y1) = (w.min.x, w.min.y, w.max.x, w.max.y);
    let (lx, ly) = (x0.saturating_sub(1), y0.saturating_sub(1));
    let (hx, hy) = (x1.saturating_add(1), y1.saturating_add(1));
    let r = |a: i64, b: i64, c: i64, d: i64| Rect {
        min: Point::new(a, b),
        max: Point::new(c, d),
    };
    [
        r(lx, ly, x0, hy),
        r(x1, ly, hx, hy),
        r(lx, ly, hx, y0),
        r(lx, y1, hx, hy),
    ]
}

/// Which way the facing edges lie apart.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Axis {
    /// Apart in `x`: the edges run along `y`.
    X,
    /// Apart in `y`: the edges run along `x`.
    Y,
}

/// The two edges facing each other across the square on one axis.
struct Pair {
    edges: ([Point; 2], [Point; 2]),
    /// How many of the two lie on the edge of the box measured in.
    on_box: u8,
    /// The shorter of the two lengths along which an edge touches the square.
    contact: i64,
}

impl Pair {
    /// Edges of shapes before the box's own, then the longer contact; a tie keeps the other.
    fn better_than(&self, other: &Pair) -> bool {
        (self.on_box, -self.contact) < (other.on_box, -other.contact)
    }
}

/// The edges on both sides of `square` on `axis`, when the boundary touches it on both.
fn pair(obstacles: &[Rect], square: &Rect, within: &Rect, axis: Axis) -> Option<Pair> {
    // (across, along) for a point, so the arithmetic below is written for vertical edges once.
    let split = |p: Point| match axis {
        Axis::X => (p.x, p.y),
        Axis::Y => (p.y, p.x),
    };
    let join = |across: i64, along: i64| match axis {
        Axis::X => Point::new(across, along),
        Axis::Y => Point::new(along, across),
    };
    let boxes: Vec<(i64, i64, i64, i64)> = obstacles
        .iter()
        .map(|o| {
            let ((a0, b0), (a1, b1)) = (split(o.min), split(o.max));
            (a0, a1, b0, b1)
        })
        .collect();
    let ((s0, t0), (s1, t1)) = (split(square.min), split(square.max));
    let ((w0, v0), (w1, v1)) = (split(within.min), split(within.max));
    // The edge on the line `across = c`, with the obstacle on the side `below` says.
    let side = |c: i64, below: bool| -> Option<((i64, i64), i64)> {
        let mut outer = Vec::new();
        let mut inner = Vec::new();
        for &(a0, a1, b0, b1) in &boxes {
            let (is_outer, is_inner) = if below {
                (a1 == c, a0 == c || (a0 < c && c < a1))
            } else {
                (a0 == c, a1 == c || (a0 < c && c < a1))
            };
            if is_outer {
                outer.push((b0, b1));
            } else if is_inner {
                inner.push((b0, b1));
            }
        }
        let runs = subtract(&union(outer), &union(inner));
        runs.into_iter()
            .map(|(lo, hi)| (lo.max(v0), hi.min(v1)))
            .filter(|&(lo, hi)| lo < hi && lo <= t1 && t0 <= hi)
            .map(|run| (run, run.1.min(t1) - run.0.max(t0)))
            .max_by_key(|&((lo, _), contact)| (contact, -lo))
    };
    let (low, low_contact) = side(s0, true)?;
    let (high, high_contact) = side(s1, false)?;
    let edge = |c: i64, (lo, hi): (i64, i64)| [join(c, lo), join(c, hi)];
    Some(Pair {
        edges: (edge(s0, low), edge(s1, high)),
        on_box: u8::from(s0 == w0) + u8::from(s1 == w1),
        contact: low_contact.min(high_contact),
    })
}

/// The intervals as disjoint ones in order, those that touch joined.
fn union(mut v: Vec<(i64, i64)>) -> Vec<(i64, i64)> {
    v.sort_unstable();
    let mut out: Vec<(i64, i64)> = Vec::with_capacity(v.len());
    for (lo, hi) in v {
        match out.last_mut() {
            Some(last) if lo <= last.1 => last.1 = last.1.max(hi),
            _ => out.push((lo, hi)),
        }
    }
    out
}

/// The parts of `a` of some length that `b` does not cover; both disjoint and in order.
fn subtract(a: &[(i64, i64)], b: &[(i64, i64)]) -> Vec<(i64, i64)> {
    let mut out = Vec::new();
    for &(lo, hi) in a {
        let mut from = lo;
        for &(c, d) in b {
            if d <= from || c >= hi {
                continue;
            }
            if c > from {
                out.push((from, c));
            }
            from = from.max(d);
        }
        if from < hi {
            out.push((from, hi));
        }
    }
    out
}
