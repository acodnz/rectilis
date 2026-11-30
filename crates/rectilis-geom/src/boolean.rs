// SPDX-License-Identifier: MIT OR Apache-2.0
//! Boolean set operations on rectilinear geometry, by a scanline over vertical slabs.
//!
//! The operands are Manhattan: every edge is horizontal or vertical. A vertical line strictly
//! inside a slab between two consecutive vertex abscissae therefore crosses horizontal edges
//! only, and crosses each of them once, so the covered intervals of one polygon are the pairs of
//! its sorted crossing heights. Each operand is the union of its polygons, which is what a layer
//! of a layout means; within one polygon the interior is taken by the even-odd rule, so a ring
//! that doubles back encloses a hole.
//!
//! Everything is integer arithmetic on database units, and the area of a result is exact.
use std::collections::{BTreeMap, BTreeSet};

use crate::{Coord, Point, Polygon, Rect, Transform};

/// A boolean set operation between two operands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BoolOp {
    /// In both operands.
    And,
    /// In either operand.
    Or,
    /// In the first operand and not the second.
    Not,
    /// In exactly one of the operands.
    Xor,
}

impl BoolOp {
    /// Whether a point covered by the operands as given belongs to the result.
    ///
    /// Shared with the octilinear engine beside this one: the rule that decides membership is the
    /// operation itself and does not depend on how the operands are swept.
    pub(crate) const fn holds(self, in_a: bool, in_b: bool) -> bool {
        match self {
            BoolOp::And => in_a && in_b,
            BoolOp::Or => in_a || in_b,
            BoolOp::Not => in_a && !in_b,
            BoolOp::Xor => in_a != in_b,
        }
    }
}

/// Why a boolean operation could not be computed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BooleanError {
    /// Operand `operand` (0 for the first, 1 for the second) has a polygon at index `polygon`
    /// with an edge that is neither horizontal nor vertical. The general fallback that would
    /// take such a polygon is not written yet.
    NotManhattan {
        /// 0 for the first operand, 1 for the second.
        operand: usize,
        /// Where the polygon sits in that operand's slice.
        polygon: usize,
    },
    /// Operand `operand` (0 for the first, 1 for the second) has a polygon at index `polygon`
    /// with an edge at an angle that is not a multiple of forty-five degrees. That is curvilinear
    /// data, which is a separate problem rather than a harder case of this one.
    NotOctilinear {
        /// 0 for the first operand, 1 for the second.
        operand: usize,
        /// Where the polygon sits in that operand's slice.
        polygon: usize,
    },
    /// Operand `operand` (0 for the first, 1 for the second) has a polygon at index `polygon`
    /// with a coordinate outside [`crate::MAX_OCT_COORD`]. Only the octilinear engine refuses
    /// this: it holds twice every coordinate, so its range is a fraction of [`crate::Coord`]'s
    /// rather than all of it, and a sum inside its sweep would overflow past that.
    ///
    /// Refused rather than wrapped. In a release build an overflow there is not a crash but a
    /// wrong ordering of a slab's bounding lines, and so a wrong area, which is the one answer
    /// this engine exists to never give.
    CoordinateOutOfRange {
        /// 0 for the first operand, 1 for the second.
        operand: usize,
        /// Where the polygon sits in that operand's slice.
        polygon: usize,
    },
}

impl std::fmt::Display for BooleanError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (operand, polygon, what) = match self {
            BooleanError::NotManhattan { operand, polygon } => {
                (operand, polygon, "an edge neither horizontal nor vertical")
            }
            BooleanError::NotOctilinear { operand, polygon } => (
                operand,
                polygon,
                "an edge at an angle that is not a multiple of forty-five degrees",
            ),
            BooleanError::CoordinateOutOfRange { operand, polygon } => (
                operand,
                polygon,
                "a coordinate past what the octilinear engine can hold doubled",
            ),
        };
        let which = if *operand == 0 { "first" } else { "second" };
        write!(f, "polygon {polygon} of the {which} operand has {what}")
    }
}

impl std::error::Error for BooleanError {}

/// A rectilinear region, held as disjoint rectangles.
///
/// The rectangles tile the region without overlapping, in column-major order: ordered by `min.x`,
/// then by `min.y`. Touching edges are shared, so a rectangle's area counts its interior and the
/// region's area is the sum.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Region {
    rects: Vec<Rect>,
}

impl Region {
    /// The disjoint rectangles covering the region.
    pub fn rects(&self) -> &[Rect] {
        &self.rects
    }

    /// True if the region covers no area.
    pub fn is_empty(&self) -> bool {
        self.rects.is_empty()
    }

    /// The region's connected pieces, each as a region of its own.
    ///
    /// Connected as closed sets: two rectangles belong to the same piece when they share an edge
    /// or a single corner, so a region that pinches to a point is one piece - which is what
    /// [`rings_through_pinches`](Region::rings_through_pinches) makes of it as well, since it
    /// walks one boundary through the pinch, and what [`rings`](Region::rings) does not, since it
    /// gives each side of the pinch a ring of its own. Each piece keeps the column-major order of
    /// the region it came from, and the pieces' areas add up to this region's area.
    ///
    /// This is what turns a rule's answer into a count of violations. A region is held as
    /// rectangles that tile an area, which says nothing about how many separate pieces there are,
    /// so a report that numbered the rectangles would turn one too-narrow channel into two or
    /// three findings and give an engineer no way to tell that from two or three real ones.
    ///
    /// The search is by column, which the column-major order gives for nothing: a run of
    /// rectangles that share a `min.x`. Two rectangles of one column cannot overlap in y, since
    /// they start at the same x and a region's rectangles never overlap, so a column's y ranges
    /// are disjoint and ascending. That is what makes both halves of the search end early. Up
    /// its own column, a rectangle touches those whose y range starts no higher than its own
    /// ends, and the first one that starts above ends the search. In a column to the right, the
    /// place where the y ranges can first touch is found by bisection rather than by a walk
    /// from the bottom, and the same y bound ends it. A column is only looked at while it
    /// starts at or left of where the rectangle ends.
    ///
    /// **Cost.** Linear in the rectangles and their adjacencies, with a logarithm for each
    /// column entered. Measured on a release build: 2,500 / 10,000 / 80,000 rectangles stacked
    /// in a single column take 0.09 / 0.31 / 2.79 ms, and spread along x, 100,000 and 400,000
    /// take 2.87 and 14.59 ms. The stacked case was the one that mattered: comparing each
    /// rectangle against every later one whose column it reaches cost 2.27 / 32.25 / 2,107 ms
    /// at those counts, four times the work for twice the rectangles, which a whole merged
    /// layer walks straight into - a region of a real block holds 2.66 million rectangles, and
    /// finding its 609,700 pieces fell from 1,686 ms to 102 ms.
    ///
    /// What is left is the geometry's own: a rectangle that genuinely touches many others, such
    /// as a bar crossing a mesh, costs one union for each of them. That is a property of the
    /// shape rather than of the search, and no case has asked for better.
    pub fn components(&self) -> Vec<Region> {
        let n = self.rects.len();
        let mut parent: Vec<usize> = (0..n).collect();
        let join = |parent: &mut [usize], i: usize, j: usize| {
            let (ra, rb) = (root_of(parent, i), root_of(parent, j));
            if ra != rb {
                parent[rb] = ra;
            }
        };
        // Where each column begins, and `n` to close the last one.
        let mut starts: Vec<usize> = (0..n)
            .filter(|&i| i == 0 || self.rects[i].min.x != self.rects[i - 1].min.x)
            .collect();
        starts.push(n);
        for c in 0..starts.len() - 1 {
            for i in starts[c]..starts[c + 1] {
                let a = self.rects[i];
                // Up its own column. The x ranges are the same, so a rectangle whose y range
                // starts no higher than `a` ends touches it, and the first one that starts above
                // ends the search: the ones after it start higher still.
                for j in (i + 1)..starts[c + 1] {
                    if self.rects[j].min.y > a.max.y {
                        break;
                    }
                    join(&mut parent, i, j);
                }
                // Then the columns to the right that `a` reaches. Every rectangle in one of them
                // starts at or right of where `a` starts, so the x ranges touch exactly when the
                // column starts at or left of where `a` ends.
                for d in (c + 1)..(starts.len() - 1) {
                    let (lo, hi) = (starts[d], starts[d + 1]);
                    if self.rects[lo].min.x > a.max.x {
                        break;
                    }
                    let from = lo + self.rects[lo..hi].partition_point(|b| b.max.y < a.min.y);
                    for j in from..hi {
                        if self.rects[j].min.y > a.max.y {
                            break;
                        }
                        join(&mut parent, i, j);
                    }
                }
            }
        }
        let mut slot_of: Vec<Option<usize>> = vec![None; n];
        let mut out: Vec<Region> = Vec::new();
        for i in 0..n {
            let root = root_of(&mut parent, i);
            let slot = match slot_of[root] {
                Some(slot) => slot,
                None => {
                    out.push(Region { rects: Vec::new() });
                    slot_of[root] = Some(out.len() - 1);
                    out.len() - 1
                }
            };
            out[slot].rects.push(self.rects[i]);
        }
        out
    }

    /// The exact area, in square database units.
    pub fn area(&self) -> u128 {
        self.rects.iter().map(Rect::area).sum()
    }

    /// The bounding rectangle, or `None` for an empty region.
    pub fn bbox(&self) -> Option<Rect> {
        self.rects.iter().copied().reduce(|acc, r| acc.union(&r))
    }

    /// Every point within `by` of the region: each rectangle grown by `by` on all four sides,
    /// and the result unioned, so two parts closer than `2 * by` become one.
    ///
    /// Dilation distributes over a union, which is why this is exact: growing each rectangle and
    /// unioning gives the same area as growing the region as a whole.
    pub fn grown(&self, by: u64) -> Region {
        if by == 0 || self.rects.is_empty() {
            return self.clone();
        }
        let by = i64::try_from(by).unwrap_or(i64::MAX);
        let polys: Vec<Polygon> = self
            .rects
            .iter()
            .map(|r| {
                rect_poly(&Rect {
                    min: Point::new(r.min.x.saturating_sub(by), r.min.y.saturating_sub(by)),
                    max: Point::new(r.max.x.saturating_add(by), r.max.y.saturating_add(by)),
                })
            })
            .collect();
        union_of(&polys)
    }

    /// The points of the region at least `by` from anything outside it, in both axes. `by` comes
    /// off each side, so what survives is what is more than `2 * by` across; a part exactly that
    /// wide vanishes with the rest.
    ///
    /// Erosion does not distribute over a union, so it is taken the way it is defined: the
    /// complement, grown, complemented again, within a box wide enough that the outside world
    /// cannot reach in.
    pub fn shrunk(&self, by: u64) -> Region {
        if by == 0 || self.rects.is_empty() {
            return self.clone();
        }
        let Some(bbox) = self.bbox() else {
            return Region { rects: vec![] };
        };
        let margin = i64::try_from(by).unwrap_or(i64::MAX).saturating_add(1);
        let universe = rect_poly(&Rect {
            min: Point::new(
                bbox.min.x.saturating_sub(margin),
                bbox.min.y.saturating_sub(margin),
            ),
            max: Point::new(
                bbox.max.x.saturating_add(margin),
                bbox.max.y.saturating_add(margin),
            ),
        });
        let mine: Vec<Polygon> = self.rects.iter().map(rect_poly).collect();
        let outside = complement(&universe, &mine).grown(by);
        let grown: Vec<Polygon> = outside.rects.iter().map(rect_poly).collect();
        complement(&universe, &grown)
    }

    /// [`shrunk`](Region::shrunk) and then [`grown`](Region::grown) by the same amount: what is
    /// more than `2 * by` across in both axes comes back whole, and what is not is gone.
    ///
    /// This is how a sliver is told from a difference that matters. A rectangle wide enough is
    /// returned exactly as it was, since shrinking and growing a box are inverse; a one-unit strip
    /// a thousand long is dropped at `by = 1`, however much area it holds.
    pub fn opened(&self, by: u64) -> Region {
        self.shrunk(by).grown(by)
    }

    /// The part of the region that can hold a `width` by `width` box: what is at least `width`
    /// across in both directions, with everything narrower gone and everything wide enough
    /// returned exactly as it was.
    ///
    /// A box and not a radius, deliberately. A radius takes the same amount off each side, so it
    /// can only ever remove an even width and cannot express "narrower than seven"; a box of the
    /// rule's own size can. `width` of 0 or 1 is no rule and returns the region.
    pub fn at_least_wide(&self, width: u64) -> Region {
        if width <= 1 || self.rects.is_empty() {
            return self.clone();
        }
        // Erosion by the box, then dilation by it: a part that cannot hold the box has nothing
        // left to grow back from, and one that can comes back whole.
        //
        // By `width - 1` and not `width`. A region is an area, not a set of points, so the
        // positions a box of exactly the region's own width can sit in are a line of no area and
        // would be lost. One less leaves a sliver of area where the box fits and none where it
        // does not: a part `a` across survives if `a - (width - 1) > 0`, which is `a >= width`,
        // and the dilation puts the `width - 1` back.
        let step = width - 1;
        self.eroded_by_box(step, step).dilated_by_box(step, step)
    }

    /// Where the region is narrower than `width`, which is the width rule: the parts a
    /// `width` by `width` box does not fit in. Empty when the rule holds everywhere.
    pub fn narrower_than(&self, width: u64) -> Region {
        if width <= 1 || self.rects.is_empty() {
            return Region { rects: vec![] };
        }
        self.without(&self.at_least_wide(width))
    }

    /// Where the gaps inside `within` are narrower than `space`, which is the spacing rule.
    ///
    /// A gap is a part of what the region does not cover, so the rule is the width rule on the
    /// region's complement - and a complement needs an edge to the world, since outside any shape
    /// the gap is infinite and no spacing rule can be broken there. `within` is that edge, and
    /// anything it does not hold is not looked at.
    pub fn gaps_narrower_than(&self, space: u64, within: Rect) -> Region {
        if space <= 1 {
            return Region { rects: vec![] };
        }
        let universe = rect_poly(&within);
        let mine: Vec<Polygon> = self.clipped(&within).rects.iter().map(rect_poly).collect();
        let gap = complement(&universe, &mine);
        // No clip afterwards: the gap is already the complement taken inside `within`, and
        // narrowing it can only return part of what it was given, so nothing can reach outside.
        // The gap against the edge of `within` is as wide as the world beyond it, which is not
        // known here, so what is judged there is the gap as that edge leaves it.
        gap.narrower_than(space)
    }

    /// Where this region is not covered by `other` with `by` to spare all round, which is the
    /// enclosure rule. Empty when every part of it is that far inside `other`.
    pub fn not_enclosed_by(&self, other: &Region, by: u64) -> Region {
        self.without(&other.shrunk_by_box(by))
    }

    /// The parts of this region that `other` also covers.
    pub fn intersected(&self, other: &Region) -> Region {
        if self.rects.is_empty() || other.rects.is_empty() {
            return Region { rects: vec![] };
        }
        let mine: Vec<Polygon> = self.rects.iter().map(rect_poly).collect();
        let theirs: Vec<Polygon> = other.rects.iter().map(rect_poly).collect();
        boolean(&mine, &theirs, BoolOp::And).expect("rectangles are rectilinear")
    }

    /// The connected pieces this predicate keeps, each returned whole.
    ///
    /// Every operation that selects is this walk with a different question, and the question is
    /// always asked of a whole piece rather than of a rectangle: the decomposition into
    /// rectangles is an implementation of the area and has no meaning a rule should see. The
    /// pieces come from [`components`](Region::components), whose rectangles are this region's
    /// own and are already disjoint, so what is kept needs no union to put back together.
    fn pieces_where(&self, keep: impl Fn(&Region) -> bool) -> Region {
        let mut rects: Vec<Rect> = Vec::new();
        for piece in self.components() {
            if keep(&piece) {
                rects.extend_from_slice(&piece.rects);
            }
        }
        rects.sort_by_key(|r| (r.min.x, r.min.y));
        Region { rects }
    }

    /// The pieces of this region that touch or overlap `other`, each returned whole.
    ///
    /// This is the selection a derived layer is usually made of - the contacts that land on a
    /// pad, the tracks that leave their well - and it is what an intersection cannot give, since
    /// an intersection answers with the overlap and this answers with the piece.
    ///
    /// Touching counts, including at a single corner, and the test for it is exact rather than
    /// approximate: coordinates are integers, so two pieces are either at distance zero or at
    /// least one unit apart, and growing a piece by one unit turns the first case into an overlap
    /// of area and leaves the second a touch of none. [`components`](Region::components) already
    /// joins rectangles that meet at a corner, and this agrees with it.
    pub fn interacting(&self, other: &Region) -> Region {
        self.pieces_where(|p| !p.grown(1).intersected(other).is_empty())
    }

    /// The pieces of this region that do not touch or overlap `other`.
    ///
    /// The complement of [`interacting`](Region::interacting) over the pieces: together the two
    /// hold every piece of this region exactly once.
    pub fn not_interacting(&self, other: &Region) -> Region {
        self.pieces_where(|p| p.grown(1).intersected(other).is_empty())
    }

    /// The pieces of this region that share area with `other`, each returned whole.
    ///
    /// A piece that only meets `other` along an edge or at a corner is not one of them, which is
    /// the difference from [`interacting`](Region::interacting).
    pub fn overlapping(&self, other: &Region) -> Region {
        self.pieces_where(|p| !p.intersected(other).is_empty())
    }

    /// The pieces of this region that share no area with `other`. A piece that touches it
    /// without overlapping is one of them.
    pub fn not_overlapping(&self, other: &Region) -> Region {
        self.pieces_where(|p| p.intersected(other).is_empty())
    }

    /// The pieces of this region that lie entirely within `other`, each returned whole.
    ///
    /// Judged by what is left of the piece once `other` is taken out of it, so a piece covered
    /// everywhere but one square unit is not inside. Nothing here looks at a bounding box or at
    /// an area, both of which would answer yes to that.
    pub fn inside(&self, other: &Region) -> Region {
        self.pieces_where(|p| p.without(other).is_empty())
    }

    /// The pieces of this region that `other` does not cover entirely.
    pub fn not_inside(&self, other: &Region) -> Region {
        self.pieces_where(|p| !p.without(other).is_empty())
    }

    /// This region with `other` taken out of it.
    pub fn without(&self, other: &Region) -> Region {
        let mine: Vec<Polygon> = self.rects.iter().map(rect_poly).collect();
        let theirs: Vec<Polygon> = other.rects.iter().map(rect_poly).collect();
        boolean(&mine, &theirs, BoolOp::Not).expect("rectangles are rectilinear")
    }

    /// Every point the box `w` by `h` covers when its lower corner is in the region: each
    /// rectangle extended by `w` and `h` at its upper sides, unioned.
    fn dilated_by_box(&self, w: u64, h: u64) -> Region {
        let (w, h) = (
            i64::try_from(w).unwrap_or(i64::MAX),
            i64::try_from(h).unwrap_or(i64::MAX),
        );
        let polys: Vec<Polygon> = self
            .rects
            .iter()
            .map(|r| {
                rect_poly(&Rect {
                    min: r.min,
                    max: Point::new(r.max.x.saturating_add(w), r.max.y.saturating_add(h)),
                })
            })
            .collect();
        union_of(&polys)
    }

    /// Where the lower corner of a `w` by `h` box can sit with the whole box inside the region.
    fn eroded_by_box(&self, w: u64, h: u64) -> Region {
        let Some(bbox) = self.bbox() else {
            return Region { rects: vec![] };
        };
        let (gw, gh) = (
            i64::try_from(w).unwrap_or(i64::MAX).saturating_add(1),
            i64::try_from(h).unwrap_or(i64::MAX).saturating_add(1),
        );
        let universe = Rect {
            min: Point::new(bbox.min.x.saturating_sub(gw), bbox.min.y.saturating_sub(gh)),
            max: Point::new(bbox.max.x.saturating_add(gw), bbox.max.y.saturating_add(gh)),
        };
        let frame = rect_poly(&universe);
        let mine: Vec<Polygon> = self.rects.iter().map(rect_poly).collect();
        // Erosion is the complement of the complement dilated by the box reflected, and the
        // reflection of "extend at the upper sides" is "extend at the lower sides".
        let outside = complement(&frame, &mine);
        let reach: Vec<Polygon> = outside
            .rects
            .iter()
            .map(|r| {
                rect_poly(&Rect {
                    min: Point::new(
                        r.min.x.saturating_sub(i64::try_from(w).unwrap_or(i64::MAX)),
                        r.min.y.saturating_sub(i64::try_from(h).unwrap_or(i64::MAX)),
                    ),
                    max: r.max,
                })
            })
            .collect();
        let grown = union_of(&reach);
        let grown_polys: Vec<Polygon> = grown.rects.iter().map(rect_poly).collect();
        complement(&frame, &grown_polys).clipped(&universe)
    }

    /// As [`shrunk`](Region::shrunk), by a box of `by` on every side rather than a radius, so an
    /// odd amount is exact: what is left is what a `2 * by + 1` box fits in, moved back.
    fn shrunk_by_box(&self, by: u64) -> Region {
        if by == 0 {
            return self.clone();
        }
        let step = i64::try_from(by).unwrap_or(i64::MAX);
        self.eroded_by_box(by.saturating_mul(2), by.saturating_mul(2))
            .translated(Point::new(step, step))
    }

    /// The region's boundary as closed rings: counter-clockwise for an outer boundary and
    /// clockwise for a hole, so the signed areas of the rings add up to [`area`](Region::area).
    /// No point sits where the boundary runs straight.
    ///
    /// This is how a region becomes geometry again. Everything the engine computes is held as
    /// rectangles that tile an area, which is exact and says nothing about shape; a writer, a
    /// renderer and anything that measures a shape want its outline.
    pub fn rings(&self) -> Vec<Polygon> {
        self.rings_turning(Turn::Left)
    }

    /// As [`rings`](Region::rings), except where the region pinches to a single corner: there the
    /// walk carries on through the corner instead of turning back, so each ring is the whole
    /// boundary between the region and one connected part of what lies outside it.
    ///
    /// This is the reading that agrees with [`components`](Region::components). A piece is
    /// connected as a closed set, so two squares meeting at a corner are one piece, and `rings`
    /// gives it two outer boundaries, one per square. Here it has one, which passes through the
    /// corner twice. A piece therefore has exactly one ring with positive area, its outer
    /// boundary, and every other ring is a hole. The price is a ring that touches itself at the
    /// corner, which is why `rings` does not do this.
    pub fn rings_through_pinches(&self) -> Vec<Polygon> {
        self.rings_turning(Turn::Right)
    }

    fn rings_turning(&self, prefer: Turn) -> Vec<Polygon> {
        if self.rects.is_empty() {
            return Vec::new();
        }
        // Every edge is directed so that the region is on its left, which is what makes an outer
        // ring counter-clockwise and a hole clockwise without either being identified as such.
        let mut edges: Vec<(Point, Point)> = Vec::new();
        for (x, lower, upper, low_side) in boundary(&self.rects, Axis::Vertical) {
            // A low side is a left edge with the region to its right, so it runs down.
            if low_side {
                edges.push((Point::new(x, upper), Point::new(x, lower)));
            } else {
                edges.push((Point::new(x, lower), Point::new(x, upper)));
            }
        }
        for (y, lower, upper, low_side) in boundary(&self.rects, Axis::Horizontal) {
            // A low side is a bottom edge with the region above it, so it runs right.
            if low_side {
                edges.push((Point::new(lower, y), Point::new(upper, y)));
            } else {
                edges.push((Point::new(upper, y), Point::new(lower, y)));
            }
        }
        stitch(split_at_vertices(edges), prefer)
    }

    /// The region a set of rings bounds, which reads [`rings`](Region::rings) back: a point is
    /// in it when an odd number of the rings go round it.
    ///
    /// Neither the order of the rings nor which way each runs matters, so a hole needs no marking
    /// and an island inside a hole is not mistaken for one. That holds for any rings that make up
    /// a region's boundary between them, because a line out from a point crosses the boundary an
    /// odd number of times exactly when the point is inside, and each crossing is of one ring.
    /// Rings that overlap without one holding the other are not a boundary, and their overlap is
    /// left out rather than counted twice.
    ///
    /// Fails only on a ring that is not Manhattan.
    pub fn from_rings(rings: &[Polygon]) -> Result<Region, BooleanError> {
        let mut edges = edges_of(rings, 0)?;
        // One polygon to the sweep, so the crossings of every ring are paired together.
        for edge in &mut edges {
            edge.poly = 0;
        }
        Ok(sweep(&edges, &[], BoolOp::Or))
    }

    /// The region under `t`, or `None` when the answer would not be a region.
    ///
    /// A region holds axis-aligned rectangles on the integer grid, so only a transform that keeps
    /// both is allowed: a rotation by a multiple of 90 degrees, a mirror, a whole-number
    /// magnification of one or more, and a whole-number displacement. Anything else is refused
    /// rather than approximated - a quarter of a turn is a region and an eighth is a diamond, and
    /// the nearest region to a diamond is not the diamond.
    ///
    /// Exact where it answers at all: the arithmetic is integer, and the image of an axis-aligned
    /// rectangle under these transforms is an axis-aligned rectangle, so no area is gained or
    /// lost. Beware that `Transform::apply_rect` is not this - it gives the *bounding box* of the
    /// transformed corners, which for a turn of 45 degrees is larger than the shape.
    pub fn transformed(&self, t: &Transform) -> Option<Region> {
        let quadrant = right_angle_turns(t.rotation_deg)?;
        let whole = |v: f64| (v.fract() == 0.0 && v.abs() < 1e18).then_some(v as i128);
        let magnification = whole(t.magnification).filter(|m| *m >= 1)?;
        let (dx, dy) = (whole(t.dx)?, whole(t.dy)?);
        let mut moved = Vec::with_capacity(self.rects.len());
        for r in &self.rects {
            let mut corners = [(0_i128, 0_i128); 4];
            for (slot, (x, y)) in corners.iter_mut().zip([
                (r.min.x, r.min.y),
                (r.max.x, r.min.y),
                (r.max.x, r.max.y),
                (r.min.x, r.max.y),
            ]) {
                // The order `Transform::apply_f64` uses: mirror, magnify, turn, move.
                let (x, y) = (i128::from(x), i128::from(y));
                let y = if t.mirror_x { -y } else { y };
                let (x, y) = (x * magnification, y * magnification);
                let (x, y) = match quadrant {
                    0 => (x, y),
                    1 => (-y, x),
                    2 => (-x, -y),
                    _ => (y, -x),
                };
                *slot = (x + dx, y + dy);
            }
            let (xs, ys): (Vec<i128>, Vec<i128>) = corners.iter().copied().unzip();
            let low = Point::new(
                i64::try_from(*xs.iter().min()?).ok()?,
                i64::try_from(*ys.iter().min()?).ok()?,
            );
            let high = Point::new(
                i64::try_from(*xs.iter().max()?).ok()?,
                i64::try_from(*ys.iter().max()?).ok()?,
            );
            moved.push(Rect {
                min: low,
                max: high,
            });
        }
        // Back through the engine, so the result keeps the invariant a region promises: disjoint
        // rectangles in column-major order, merged where a turn left them abutting.
        let polys: Vec<Polygon> = moved.iter().map(rect_poly).collect();
        Some(union_of(&polys))
    }

    /// The region moved by `by`, which changes no area and no boundary.
    pub fn translated(&self, by: Point) -> Region {
        Region {
            rects: self
                .rects
                .iter()
                .map(|r| Rect {
                    min: Point::new(r.min.x.saturating_add(by.x), r.min.y.saturating_add(by.y)),
                    max: Point::new(r.max.x.saturating_add(by.x), r.max.y.saturating_add(by.y)),
                })
                .collect(),
        }
    }

    /// The length of the region's boundary, exactly, holes included.
    ///
    /// Not the sum of the rectangles' perimeters: where two of them abut, the edge they share is
    /// inside the region and is not boundary. An edge counts where it has the region on one side
    /// and not the other, which for a set of disjoint rectangles is where a left side and a right
    /// side do not coincide.
    pub fn perimeter(&self) -> u128 {
        let mut total = 0u128;
        for (_, lower, upper, _) in boundary(&self.rects, Axis::Vertical) {
            total += span_len(lower, upper);
        }
        for (_, lower, upper, _) in boundary(&self.rects, Axis::Horizontal) {
            total += span_len(lower, upper);
        }
        total
    }

    /// The part of the region inside `to`, still disjoint rectangles in the same order. A
    /// rectangle that only touches `to` along an edge encloses no area and is dropped, so an
    /// abutting box clips to nothing rather than to a line.
    pub fn clipped(&self, to: &Rect) -> Region {
        if to.min.x > to.max.x || to.min.y > to.max.y {
            // A box enclosing nothing selects nothing. Said here as well as in `Rect`, because
            // this is where a caller's box arrives: a review found an inverted box reaching the
            // spacing rule through here and being answered rather than refused.
            return Region { rects: vec![] };
        }
        Region {
            rects: self
                .rects
                .iter()
                .filter_map(|r| r.intersection(to))
                .filter(|r| r.area() > 0)
                .collect(),
        }
    }
}

/// Quarter turns anticlockwise for a rotation that is a multiple of 90 degrees, else `None`.
pub(crate) fn right_angle_turns(degrees: f64) -> Option<i32> {
    if !degrees.is_finite() {
        return None;
    }
    let quarters = degrees / 90.0;
    let nearest = quarters.round();
    // The same tolerance the transform itself allows, so the two agree on what a right angle is.
    if (quarters - nearest).abs() > 1e-9 / 90.0 {
        return None;
    }
    Some(nearest.rem_euclid(4.0) as i32)
}

/// Which sides of the rectangles a boundary sweep is looking at.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Axis {
    /// Left and right sides, grouped by x; the segments run in y.
    Vertical,
    /// Bottom and top sides, grouped by y; the segments run in x.
    Horizontal,
}

/// The boundary segments of a set of disjoint rectangles along one axis, as
/// `(where, from, to)`.
///
/// At each coordinate the sides that have the region to one side are collected apart from those
/// that have it to the other, and the boundary is where exactly one of the two covers: an edge
/// covered by both is shared by two rectangles and lies inside the region. Rectangles touching
/// only at a corner share no length, so nothing is lost there.
fn boundary(rects: &[Rect], axis: Axis) -> Vec<(Coord, Coord, Coord, bool)> {
    let sides = |r: &Rect| match axis {
        Axis::Vertical => (r.min.x, r.max.x, r.min.y, r.max.y),
        Axis::Horizontal => (r.min.y, r.max.y, r.min.x, r.max.x),
    };
    // Low side (region above or to the right) and high side (region below or to the left).
    let mut low: BTreeMap<Coord, Vec<(Coord, Coord)>> = BTreeMap::new();
    let mut high: BTreeMap<Coord, Vec<(Coord, Coord)>> = BTreeMap::new();
    for r in rects {
        let (at_low, at_high, from, to) = sides(r);
        if from == to {
            continue;
        }
        low.entry(at_low).or_default().push((from, to));
        high.entry(at_high).or_default().push((from, to));
    }
    let mut out = Vec::new();
    let coords: BTreeSet<Coord> = low.keys().chain(high.keys()).copied().collect();
    let none = Vec::new();
    for at in coords {
        let a = low.get(&at).unwrap_or(&none);
        let b = high.get(&at).unwrap_or(&none);
        for (from, to, low) in either_but_not_both(a, b) {
            out.push((at, from, to, low));
        }
    }
    out
}

/// The parts of the line covered by exactly one of `a` and `b`, as merged runs, each saying
/// whether it was `a` that covered it. Each list is a set of intervals that may overlap within
/// itself; the sweep counts depth per list, so overlap within one list is covered once.
fn either_but_not_both(a: &[Span], b: &[Span]) -> Vec<(Coord, Coord, bool)> {
    let mut events: Vec<(Coord, usize, i32)> = Vec::with_capacity((a.len() + b.len()) * 2);
    for (list, spans) in [(0usize, a), (1, b)] {
        for &(from, to) in spans {
            events.push((from, list, 1));
            events.push((to, list, -1));
        }
    }
    events.sort_unstable();
    let mut out: Vec<(Coord, Coord, bool)> = Vec::new();
    let (mut depth_a, mut depth_b) = (0i32, 0i32);
    let mut open: Option<(Coord, bool)> = None;
    let mut i = 0;
    while i < events.len() {
        let at = events[i].0;
        while i < events.len() && events[i].0 == at {
            if events[i].1 == 0 {
                depth_a += events[i].2;
            } else {
                depth_b += events[i].2;
            }
            i += 1;
        }
        let covered = (depth_a > 0, depth_b > 0);
        let inside = covered.0 != covered.1;
        match (open, inside) {
            (None, true) => open = Some((at, covered.0)),
            (Some((from, low)), false) => {
                if from != at {
                    match out.last_mut() {
                        Some(last) if last.1 == from && last.2 == low => last.1 = at,
                        _ => out.push((from, at, low)),
                    }
                }
                open = None;
            }
            // A run whose side changes without a gap is two runs, not one.
            (Some((from, low)), true) if low != covered.0 => {
                if from != at {
                    out.push((from, at, low));
                }
                open = Some((at, covered.0));
            }
            _ => {}
        }
    }
    out
}

/// Cuts every edge where another edge's end touches its middle, so that each end of an edge is a
/// place the walk can turn and nothing runs through a junction.
///
/// It never has anything to cut for a boundary this module produces, and no test can tell it from
/// its absence: a run is split wherever the covering side changes, and that is exactly where a
/// perpendicular edge attaches, since the rectangle whose corner is there has a side that changes
/// the covering. Two thousand random regions agree. It is here so that [`stitch`] is correct for
/// any set of rectilinear edges rather than only for those, and it is one of a pair with
/// [`without_straight_points`], which removes the points it would add.
fn split_at_vertices(edges: Vec<(Point, Point)>) -> Vec<(Point, Point)> {
    let mut along_x: BTreeMap<Coord, BTreeSet<Coord>> = BTreeMap::new();
    let mut along_y: BTreeMap<Coord, BTreeSet<Coord>> = BTreeMap::new();
    for (a, b) in &edges {
        for p in [a, b] {
            along_x.entry(p.x).or_default().insert(p.y);
            along_y.entry(p.y).or_default().insert(p.x);
        }
    }
    let mut out = Vec::with_capacity(edges.len());
    for (a, b) in edges {
        let vertical = a.x == b.x;
        let (from, to) = if vertical { (a.y, b.y) } else { (a.x, b.x) };
        let (lower, upper) = if from < to { (from, to) } else { (to, from) };
        let touching = if vertical {
            &along_x[&a.x]
        } else {
            &along_y[&a.y]
        };
        let mut cuts: Vec<Coord> = vec![lower];
        cuts.extend(
            touching
                .range((
                    std::ops::Bound::Excluded(lower),
                    std::ops::Bound::Excluded(upper),
                ))
                .copied(),
        );
        cuts.push(upper);
        let at = |v: Coord| {
            if vertical {
                Point::new(a.x, v)
            } else {
                Point::new(v, a.y)
            }
        };
        if from < to {
            for w in cuts.windows(2) {
                out.push((at(w[0]), at(w[1])));
            }
        } else {
            for w in cuts.windows(2).rev() {
                out.push((at(w[1]), at(w[0])));
            }
        }
    }
    out
}

/// The unit step from `a` to `b`, which for a rectilinear edge is one of four directions.
///
/// Compared rather than subtracted: an edge across the whole coordinate range is longer than a
/// coordinate holds.
fn step(a: Point, b: Point) -> (i64, i64) {
    (b.x.cmp(&a.x) as i64, b.y.cmp(&a.y) as i64)
}

/// Which way the walk turns where more than one edge leaves a point.
#[derive(Clone, Copy)]
enum Turn {
    /// Leftmost first: the walk stays on the side of the region it arrived on, so two shapes
    /// meeting at a corner are two rings.
    Left,
    /// Rightmost first: the walk stays on the side of the outside it arrived on, so two shapes
    /// meeting at a corner are one ring that touches itself, and two holes meeting at a corner
    /// are two.
    Right,
}

/// Follows the directed edges into closed rings.
///
/// Where more than one edge leaves a point - the region pinching to a corner - `prefer` decides
/// which is taken: see [`Turn`].
fn stitch(edges: Vec<(Point, Point)>, prefer: Turn) -> Vec<Polygon> {
    let mut leaving: BTreeMap<(Coord, Coord), Vec<usize>> = BTreeMap::new();
    for (i, (a, _)) in edges.iter().enumerate() {
        leaving.entry((a.x, a.y)).or_default().push(i);
    }
    let mut used = vec![false; edges.len()];
    let mut rings = Vec::new();
    for start in 0..edges.len() {
        if used[start] {
            continue;
        }
        let mut ring: Vec<Point> = Vec::new();
        let mut current = start;
        loop {
            used[current] = true;
            let (a, b) = edges[current];
            ring.push(a);
            let heading = step(a, b);
            let (left, right) = ((-heading.1, heading.0), (heading.1, -heading.0));
            // The preferred side, straight, the other side, back: the first that is there and not
            // yet walked.
            let turns = match prefer {
                Turn::Left => [left, heading, right, (-heading.0, -heading.1)],
                Turn::Right => [right, heading, left, (-heading.0, -heading.1)],
            };
            let options = leaving.get(&(b.x, b.y)).map_or(&[][..], Vec::as_slice);
            let mut next = None;
            for turn in turns {
                next = options
                    .iter()
                    .copied()
                    .find(|&i| (!used[i] || i == start) && step(edges[i].0, edges[i].1) == turn);
                if next.is_some() {
                    break;
                }
            }
            match next {
                Some(i) if i != start => current = i,
                // Back at the start, or nowhere to go: the ring is closed either way.
                _ => break,
            }
        }
        if ring.len() >= 4 {
            rings.push(Polygon {
                points: without_straight_points(ring),
            });
        }
    }
    rings
}

/// Drops the points a ring passes straight through, so a corner is a corner. Paired with
/// [`split_at_vertices`]: it undoes the points that cutting adds, and like it, has nothing to do
/// for a boundary this module produces.
fn without_straight_points(ring: Vec<Point>) -> Vec<Point> {
    let n = ring.len();
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let before = ring[(i + n - 1) % n];
        let here = ring[i];
        let after = ring[(i + 1) % n];
        if step(before, here) != step(here, after) {
            out.push(here);
        }
    }
    out
}

/// `to - from` as a length, saturated.
fn span_len(from: Coord, to: Coord) -> u128 {
    u128::try_from(i128::from(to) - i128::from(from)).unwrap_or(0)
}

/// A rectangle as a counter-clockwise polygon.
pub(crate) fn rect_poly(r: &Rect) -> Polygon {
    Polygon {
        points: vec![
            r.min,
            Point::new(r.max.x, r.min.y),
            r.max,
            Point::new(r.min.x, r.max.y),
        ],
    }
}

/// The union of rectilinear polygons. Rectangles are rectilinear by construction, so the engine
/// cannot refuse them.
fn union_of(polys: &[Polygon]) -> Region {
    boolean(polys, &[], BoolOp::Or).expect("rectangles are rectilinear")
}

/// `within` with `holes` taken out of it. Both are rectilinear by construction.
pub(crate) fn complement(within: &Polygon, holes: &[Polygon]) -> Region {
    boolean(std::slice::from_ref(within), holes, BoolOp::Not).expect("rectangles are rectilinear")
}

/// The union of `polys`: one layer merged into the area it covers.
///
/// This is what an operand of [`boolean`] already means, named because merge is an operation in
/// its own right: the polygons of a layer, however they overlap, as the area they cover.
/// The representative of `i`'s set, halving the path on the way up.
pub(crate) fn root_of(parent: &mut [usize], mut i: usize) -> usize {
    while parent[i] != i {
        parent[i] = parent[parent[i]];
        i = parent[i];
    }
    i
}

/// The union of a set of polygons as one region, with every overlap and every shared edge
/// resolved. The same as `Or` against no second operand, named because that is what a caller
/// asking for a merged layer means.
pub fn merge(polys: &[Polygon]) -> Result<Region, BooleanError> {
    boolean(polys, &[], BoolOp::Or)
}

/// `a op b`, with each operand the union of its polygons.
///
/// # Examples
///
/// Two squares overlapping by half, every way of combining them:
///
/// ```
/// use rectilis_geom::{BoolOp, Point, Polygon, boolean};
///
/// let square = |x: i64| Polygon {
///     points: vec![
///         Point::new(x, 0),
///         Point::new(x + 100, 0),
///         Point::new(x + 100, 100),
///         Point::new(x, 100),
///     ],
/// };
/// let (a, b) = ([square(0)], [square(50)]);
///
/// assert_eq!(boolean(&a, &b, BoolOp::And)?.area(), 50 * 100);
/// assert_eq!(boolean(&a, &b, BoolOp::Or)?.area(), 150 * 100);
/// assert_eq!(boolean(&a, &b, BoolOp::Not)?.area(), 50 * 100);
/// assert_eq!(boolean(&a, &b, BoolOp::Xor)?.area(), 2 * 50 * 100);
///
/// // The result is disjoint rectangles, so an area is a sum and never double-counts.
/// let xor = boolean(&a, &b, BoolOp::Xor)?;
/// assert_eq!(xor.rects().len(), 2);
/// # Ok::<(), rectilis_geom::BooleanError>(())
/// ```
///
/// Fails only on a polygon that is not Manhattan; an empty operand is a region covering nothing,
/// so `Not` with an empty second operand returns the first.
pub fn boolean(a: &[Polygon], b: &[Polygon], op: BoolOp) -> Result<Region, BooleanError> {
    let ea = edges_of(a, 0)?;
    let eb = edges_of(b, 1)?;
    Ok(sweep(&ea, &eb, op))
}

/// A horizontal edge of one polygon, spanning `x0 < x1` at height `y`.
struct HEdge {
    x0: Coord,
    x1: Coord,
    y: Coord,
    /// Which polygon of the operand the edge belongs to.
    poly: u32,
}

/// Every horizontal edge of every polygon, tagged with its polygon.
fn edges_of(polys: &[Polygon], operand: usize) -> Result<Vec<HEdge>, BooleanError> {
    let mut out = Vec::new();
    for (i, p) in polys.iter().enumerate() {
        let pts = &p.points;
        for j in 0..pts.len() {
            let (s, e) = (pts[j], pts[(j + 1) % pts.len()]);
            if s.y == e.y {
                if s.x != e.x {
                    out.push(HEdge {
                        x0: s.x.min(e.x),
                        x1: s.x.max(e.x),
                        y: s.y,
                        poly: u32::try_from(i).unwrap_or(u32::MAX),
                    });
                }
            } else if s.x != e.x {
                return Err(BooleanError::NotManhattan {
                    operand,
                    polygon: i,
                });
            }
        }
    }
    Ok(out)
}

/// A closed interval of the scan line, `lo <= hi`.
type Span = (Coord, Coord);

/// The scanline itself: one pass over the slabs between consecutive abscissae.
fn sweep(a: &[HEdge], b: &[HEdge], op: BoolOp) -> Region {
    let mut xs: Vec<Coord> = a.iter().chain(b).flat_map(|e| [e.x0, e.x1]).collect();
    xs.sort_unstable();
    xs.dedup();

    let mut out: Vec<Rect> = Vec::new();
    // The run of slabs whose result is `run_spans`, still open at `run_x0`.
    let mut run: Option<(Coord, Vec<Span>)> = None;
    let (mut sa, mut sb) = (Scan::new(a), Scan::new(b));

    for w in xs.windows(2) {
        let x0 = w[0];
        let spans = combine(&sa.spans_at(x0), &sb.spans_at(x0), op);
        match &mut run {
            // The result is unchanged across the slab boundary: widen the open run.
            Some((_, open)) if *open == spans => {}
            Some((rx0, open)) => {
                flush(&mut out, *rx0, x0, open);
                *rx0 = x0;
                *open = spans;
            }
            None => run = Some((x0, spans)),
        }
    }
    // The last slab ends at the last abscissa, which no window opens, so the run closes here.
    if let (Some((rx0, open)), Some(&end)) = (run, xs.last()) {
        flush(&mut out, rx0, end, &open);
    }
    Region { rects: out }
}

/// Emits one rectangle per span of a closed run of slabs.
fn flush(out: &mut Vec<Rect>, x0: Coord, x1: Coord, spans: &[Span]) {
    for &(lo, hi) in spans {
        out.push(Rect {
            min: Point::new(x0, lo),
            max: Point::new(x1, hi),
        });
    }
}

/// The active horizontal edges of one operand, advanced left to right.
struct Scan<'e> {
    /// Edges by ascending `x0`.
    by_start: Vec<&'e HEdge>,
    next: usize,
    active: Vec<&'e HEdge>,
}

impl<'e> Scan<'e> {
    fn new(edges: &'e [HEdge]) -> Scan<'e> {
        let mut by_start: Vec<&HEdge> = edges.iter().collect();
        by_start.sort_unstable_by_key(|e| e.x0);
        Scan {
            by_start,
            next: 0,
            active: Vec::new(),
        }
    }

    /// The covered spans of the slab starting at `x`: the union over polygons of the even-odd
    /// pairs of their crossing heights.
    fn spans_at(&mut self, x: Coord) -> Vec<Span> {
        while self.next < self.by_start.len() && self.by_start[self.next].x0 <= x {
            self.active.push(self.by_start[self.next]);
            self.next += 1;
        }
        self.active.retain(|e| e.x1 > x);

        let mut per_poly: Vec<(u32, Coord)> = self.active.iter().map(|e| (e.poly, e.y)).collect();
        per_poly.sort_unstable();

        let mut spans: Vec<Span> = Vec::new();
        let mut i = 0;
        while i < per_poly.len() {
            let poly = per_poly[i].0;
            let start = i;
            while i < per_poly.len() && per_poly[i].0 == poly {
                i += 1;
            }
            // The crossings of one polygon come in pairs; each pair is an interior interval.
            for pair in per_poly[start..i].as_chunks::<2>().0 {
                if pair[0].1 != pair[1].1 {
                    spans.push((pair[0].1, pair[1].1));
                }
            }
        }
        // The spans of different polygons may overlap; `combine` rebuilds its result from every
        // boundary and tests membership with `covers`, so it does not need them disjoint.
        spans
    }
}

/// `a op b` on two sorted, disjoint span lists, by a sweep along the scan line.
fn combine(a: &[Span], b: &[Span], op: BoolOp) -> Vec<Span> {
    // Every boundary at which membership of either operand can change.
    let mut ys: Vec<Coord> = a.iter().chain(b).flat_map(|&(lo, hi)| [lo, hi]).collect();
    ys.sort_unstable();
    ys.dedup();

    let mut out: Vec<Span> = Vec::new();
    for w in ys.windows(2) {
        let (lo, hi) = (w[0], w[1]);
        if !op.holds(covers(a, lo), covers(b, lo)) {
            continue;
        }
        match out.last_mut() {
            Some(last) if last.1 == lo => last.1 = hi,
            _ => out.push((lo, hi)),
        }
    }
    out
}

/// True if a sorted, disjoint span list covers the sliver that starts at `lo`.
fn covers(spans: &[Span], lo: Coord) -> bool {
    spans.iter().any(|&(a, b)| a <= lo && lo < b)
}
