// SPDX-License-Identifier: MIT OR Apache-2.0
//! Boolean set operations on octilinear geometry, by a scanline over vertical slabs.
//!
//! The operands are octilinear: every edge is horizontal, vertical, or at forty-five degrees. The
//! rectilinear engine beside this one relies on a covered interval being *constant* across a slab,
//! which holds only while every edge is horizontal. Here an edge is `y = m*x + c` with `m` one of
//! `-1`, `0` and `1`, so a covered interval's endpoints are linear in `x` and the general slab is a
//! trapezoid with vertical sides rather than a rectangle. That one change is the whole difference;
//! everything below follows from it.
//!
//! Two consequences are worth stating before the code.
//!
//! **Coordinates are doubled.** Two edges of different slope cross inside a slab, and the covered
//! interval changes there, so every crossing abscissa has to be a slab boundary. `y = x + p` and
//! `y = -x + q` cross at `x = (q - p) / 2`, a half-integer, so the engine works in half database
//! units held as integers: every vertex of the decomposition, crossings included, is then exact.
//!
//! **Area is counted in eighths of a square database unit.** A trapezoid between doubled abscissae
//! has an area that is a multiple of a quarter in doubled units, which is a multiple of an eighth
//! in real ones. So the area stays an exact integer and it is the *unit* that changes, not the
//! exactness. Nothing here rounds.
//!
//! An edge at any other angle is refused. That is curvilinear data, and it is a separate problem
//! rather than a harder case of this one.
//!
//! **The doubling costs range, and the cost is [`MAX_OCT_COORD`].** An operand's coordinates are
//! [`crate::Coord`], which is `i64`, and this engine holds twice each of them and compares
//! intercepts built from them, so what it can take is a fraction of what the type can. Beyond the
//! bound a sum inside the sweep would overflow - which in a release build is not a crash but a
//! wrong ordering of a slab's lines, and so a wrong area - so an operand past it is refused at the
//! input, where it can be named. At a picometre grid the bound is a million kilometres, so nothing
//! real is given up.
use std::collections::{BTreeMap, BTreeSet};

use crate::boolean::{right_angle_turns, root_of};
use crate::{BoolOp, BooleanError, Coord, Point, Polygon, Rect, Transform};

/// A coordinate in half database units: twice a [`crate::Coord`], so that a crossing of two diagonal
/// edges is an integer.
pub type Half = i64;

/// The largest coordinate, in either axis, that an octilinear operand may use.
///
/// Two to the sixtieth. The engine holds twice every coordinate and builds intercepts of up to
/// twice the sum of a vertex's two, so a coordinate at the bound makes a `Half` of 2^61 and an
/// intercept of 2^62, both of which `i64` holds with room to spare. A coordinate past it would
/// overflow one of those, and the sweep would then order a slab's lines wrongly and report a wrong
/// area without failing - so [`boolean_oct`] refuses it instead.
///
/// It is not a limit anything real meets. A 300 mm wafer on a picometre grid is 3e14 database
/// units; this is 1.15e18, a million kilometres at the same grid.
pub const MAX_OCT_COORD: Coord = 1 << 60;

/// A trapezoid with vertical sides, in half database units.
///
/// The sides are at `x0 < x1`. The left side runs from `lo0` to `hi0` and the right from `lo1` to
/// `hi1`, with `lo <= hi` on each; either side may be degenerate, which is how a triangle is held.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Trapezoid {
    /// The left side's x.
    pub x0: Half,
    /// The right side's x, which is greater than `x0`.
    pub x1: Half,
    /// The bottom of the left side.
    pub lo0: Half,
    /// The top of the left side, which is `lo0` where that side is degenerate.
    pub hi0: Half,
    /// The bottom of the right side.
    pub lo1: Half,
    /// The top of the right side, which is `lo1` where that side is degenerate.
    pub hi1: Half,
}

impl Trapezoid {
    /// The area, in eighths of a square database unit, exactly.
    ///
    /// The trapezoid's area in doubled units is `(x1 - x0) * ((hi0 - lo0) + (hi1 - lo1)) / 2`, and
    /// a doubled unit of area is a quarter of a real one, so the expression below - the same thing
    /// without the halving - is already in eighths. That is why the halving is absent rather than
    /// forgotten: dividing would be the only inexact step in the engine.
    pub fn area_eighths(&self) -> u128 {
        let w = u128::from(self.x0.abs_diff(self.x1));
        let h = u128::from(self.lo0.abs_diff(self.hi0)) + u128::from(self.lo1.abs_diff(self.hi1));
        w * h
    }
}

/// The length of an octilinear boundary, exactly: `orthogonal + diagonal * sqrt(2)`, in half
/// database units.
///
/// Two numbers rather than one because one cannot hold it. An octilinear boundary is a whole
/// number of orthogonal steps and a whole number of diagonal ones, and a diagonal step is
/// `sqrt(2)` long; since 1 and `sqrt(2)` are linearly independent over the rationals the pair is
/// unique, so nothing is lost by keeping them apart and nothing but an approximation could put
/// them together. [`approximately`](Perimeter::approximately) does that, at the edge, where an
/// approximation belongs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Perimeter {
    /// The total length of the horizontal and vertical parts, in half database units.
    pub orthogonal: u128,
    /// The number of half database units crossed diagonally; the length of that part is this
    /// times `sqrt(2)`.
    pub diagonal: u128,
}

impl Perimeter {
    /// The length as one number, in half database units.
    ///
    /// The only approximation the engine will make, and it is the caller's to ask for.
    pub fn approximately(&self) -> f64 {
        #![allow(clippy::cast_precision_loss)]
        self.orthogonal as f64 + self.diagonal as f64 * std::f64::consts::SQRT_2
    }
}

/// Which way [`OctRegion::rounded`] moves a boundary that sits between two whole units.
///
/// A direction and not a nearest: rounding to the nearest would give neither a subset nor a
/// superset, and the whole reason for rounding in two directions is that each answer is then one
/// or the other and the pair brackets the truth.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rounding {
    /// Every boundary moves away from the middle, so the answer **contains** the region.
    Outward,
    /// Every boundary moves towards the middle, so the answer is **contained by** the region. A
    /// part with nothing left of it is dropped rather than kept as a sliver of no area.
    Inward,
}

/// An octilinear region, held as trapezoids with vertical sides.
///
/// The trapezoids tile the region without overlapping, ordered by their left side, then their
/// right, then their lower edge. The sweep emits one column of them at a time, so that reads as
/// column-major; [`clipped`](OctRegion::clipped) splits the trapezoids of one column at different
/// abscissae, because where a side of the box crosses a side of a trapezoid depends on the
/// trapezoid, so after a clip a left side no longer implies a right one. The weaker order is the
/// one that always holds, and it is the one promised.
///
/// This is the octilinear counterpart of [`crate::Region`] and deliberately not the same type: a region whose
/// perimeter is one number and a region whose perimeter is a pair of numbers cannot be one type
/// without breaking the first, and `Region` is already public in two language surfaces.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OctRegion {
    traps: Vec<Trapezoid>,
}

impl OctRegion {
    /// The region's connected pieces, each as a region of its own.
    ///
    /// Connected as closed sets, as [`crate::Region::components`] is: two parts meeting at a
    /// single point are one piece. This is what turns a rule's answer into a count of violations,
    /// and without it an octilinear check could find a violation and have no way to say how many
    /// there were.
    ///
    /// **Why the rectilinear search does not transfer.** There, two rectangles belong together
    /// when they share a vertical side or a horizontal one, and a column's y ranges are disjoint
    /// and ascending. Here a trapezoid's top and bottom are sloped lines, so "the y range" is a
    /// function of x rather than an interval, and the join that holds a diamond together is one
    /// trapezoid's right side against the other's left - which a rectangle search would miss,
    /// reporting one diamond as two violations.
    ///
    /// **Two trapezoids touch exactly when their closures meet, and the ends of their shared
    /// range decide it.** Take `[xa, xb]` with `xa = max(x0)` and `xb = min(x1)`: they are apart
    /// when `xa > xb`, and `xa == xb` is a vertical side against a vertical side. Over that range
    /// each one's lower and upper boundary is a straight line, so the two closed y intervals meet
    /// somewhere in it if and only if they meet at `xa` or at `xb`. The reason is the tiling: if
    /// one were below the other at `xa` and above it at `xb`, the two boundaries would cross, and
    /// crossing boundaries mean overlapping area, which a region's trapezoids never have. A touch
    /// strictly inside the range with a gap at both ends needs that same crossing, and two
    /// distinct straight lines cannot be tangent. So four evaluations settle it, in integers.
    ///
    /// Each piece keeps the order of the region it came from, and the pieces' areas add up to
    /// this region's.
    ///
    /// **Cost.** Linear in the trapezoids and their adjacencies. The trapezoids are ordered by
    /// their left side, so the scan from one stops at the first that starts past where it ends.
    /// Within reach it is a walk rather than a bisection, which is what the weaker order after a
    /// [`clipped`](OctRegion::clipped) allows: a left side no longer implies a right one, so a
    /// column's y ranges are not an ascending sequence to search.
    pub fn components(&self) -> Vec<OctRegion> {
        let n = self.traps.len();
        let mut parent: Vec<usize> = (0..n).collect();
        for i in 0..n {
            let a = self.traps[i];
            for j in (i + 1)..n {
                let b = self.traps[j];
                // Ordered by the left side, so once a later trapezoid starts past where this one
                // ends, no trapezoid after it can touch this one either.
                if b.x0 > a.x1 {
                    break;
                }
                if touching(&a, &b) {
                    let (ra, rb) = (root_of(&mut parent, i), root_of(&mut parent, j));
                    if ra != rb {
                        parent[rb] = ra;
                    }
                }
            }
        }
        let mut slot_of: Vec<Option<usize>> = vec![None; n];
        let mut out: Vec<OctRegion> = Vec::new();
        for i in 0..n {
            let root = root_of(&mut parent, i);
            let slot = match slot_of[root] {
                Some(slot) => slot,
                None => {
                    out.push(OctRegion { traps: Vec::new() });
                    slot_of[root] = Some(out.len() - 1);
                    out.len() - 1
                }
            };
            out[slot].traps.push(self.traps[i]);
        }
        out
    }

    /// The disjoint trapezoids covering the region.
    pub fn trapezoids(&self) -> &[Trapezoid] {
        &self.traps
    }

    /// True if the region covers no area.
    pub fn is_empty(&self) -> bool {
        self.traps.is_empty()
    }

    /// The area, in eighths of a square database unit, exactly.
    pub fn area_eighths(&self) -> u128 {
        self.traps.iter().map(Trapezoid::area_eighths).sum()
    }

    /// The region's boundary as closed rings, **in half database units**, counter-clockwise for an
    /// outer boundary and clockwise for a hole, so the signed areas of the rings add up to
    /// [`area_eighths`](OctRegion::area_eighths). No point sits where the boundary runs straight.
    ///
    /// The unit is the contract and not an oversight. Where two diagonal edges cross, the vertex
    /// is at a half database unit, so an outline in whole units could only round it, lose it or
    /// refuse to give it - and that would be the only inexact step in the engine. Doubling is what
    /// a caller pays for exactness, and halving twice-the-area is why the unit works out: twice a
    /// ring's signed area by the shoelace formula is already in eighths of a square unit.
    pub fn rings(&self) -> Vec<Polygon> {
        stitch(split_at_vertices(boundary(&self.traps)))
    }

    /// The box the region fits in, **in half database units**, or `None` when it covers nothing.
    ///
    /// In halves for the same reason the outline is: the extreme point of a region can be where
    /// two diagonal edges cross, which is at a half unit, so a box in whole units could only be
    /// loose or wrong. A caller that needs whole units rounds it outward, which keeps it a box the
    /// region fits in; rounding it inward would not.
    ///
    /// Tight: each of its four sides is touched by the region. The trapezoids are ordered by their
    /// left side, so the abscissae could be read off the ends, but the ordinates could not and
    /// reading half of it one way would only hide that.
    pub fn bbox_halves(&self) -> Option<Rect> {
        let mut traps = self.traps.iter();
        let first = traps.next()?;
        let mut box_ = Rect {
            min: Point::new(first.x0, first.lo0.min(first.lo1)),
            max: Point::new(first.x1, first.hi0.max(first.hi1)),
        };
        for t in traps {
            box_.min.x = box_.min.x.min(t.x0);
            box_.max.x = box_.max.x.max(t.x1);
            box_.min.y = box_.min.y.min(t.lo0.min(t.lo1));
            box_.max.y = box_.max.y.max(t.hi0.max(t.hi1));
        }
        Some(box_)
    }

    /// The region cut to `to`, whose coordinates are whole database units.
    ///
    /// Cutting rather than sweeping, which is what a region walked in pieces needs: an answer is
    /// computed over a window and then cut back to the piece it was asked about. A trapezoid cut
    /// by a box is not always one trapezoid - a horizontal side of the box crosses a diagonal
    /// side of the trapezoid, and the shape changes there - so the cut is split at every such
    /// crossing, all of which are integers in half units.
    pub fn clipped(&self, to: &Rect) -> OctRegion {
        if to.min.x >= to.max.x || to.min.y >= to.max.y {
            // A box of no area selects nothing. Said here rather than left to the clamping below,
            // which panics on an inverted box because `i64::clamp` does - a review found that
            // through `gaps_narrower_than`, where a degenerate window is a normal thing for a
            // tiled walk to ask about.
            return OctRegion::default();
        }
        // Clamped to [`MAX_OCT_COORD`] before doubling, because a box is a question asked about
        // the geometry and not geometry itself: that bound limits what an operand may be, so a
        // caller may legitimately ask about a box wider than any operand, and doubling such a box
        // would leave `i64`. The rectilinear engine takes any box at all, and this one aborted -
        // which is the asymmetry a review caught.
        //
        // Clamped and not refused, because it changes no answer. Every trapezoid lies within
        // `MAX_OCT_COORD` in whole units, so the part of a box outside that bound holds nothing to
        // cut: a box clamped to it meets the same trapezoids as the box given. A box wholly
        // outside collapses to no width and cuts everything away, which is what it should do.
        let (x0, y0, x1, y1) = doubled(to);
        let mut traps = Vec::new();
        for t in &self.traps {
            let (a, b) = (t.x0.max(x0), t.x1.min(x1));
            if a >= b {
                // An early-out and not a correctness guard: with no width there is one cut, and
                // one cut makes no pair. A mutation pass says as much, by surviving here.
                continue;
            }
            let lo = Lin::through(t.x0, t.lo0, t.x1, t.lo1);
            let hi = Lin::through(t.x0, t.hi0, t.x1, t.hi1);

            // Where a side meets the top or bottom of the box. Between two consecutive of these a
            // side is wholly inside the box's band, wholly below it or wholly above it, so
            // clamping its ends is exact and what is left is a trapezoid again.
            let mut cuts = vec![a, b];
            for line in [lo, hi] {
                for y in [y0, y1] {
                    if let Some(x) = line.reaches(y) {
                        // Strictly inside. Relaxing either bound is an equivalent mutation, since
                        // both are in the list already and the list is deduplicated; strict is
                        // kept because it says what is meant.
                        if a < x && x < b {
                            cuts.push(x);
                        }
                    }
                }
            }
            cuts.sort_unstable();
            cuts.dedup();

            for w in cuts.windows(2) {
                let clamp = |v: Half| v.clamp(y0, y1);
                let piece = Trapezoid {
                    x0: w[0],
                    x1: w[1],
                    lo0: clamp(lo.at(w[0])),
                    hi0: clamp(hi.at(w[0])),
                    lo1: clamp(lo.at(w[1])),
                    hi1: clamp(hi.at(w[1])),
                };
                // Unlike the sweep, a cut really can leave nothing: a trapezoid wholly above the
                // box keeps its width and loses all of its height.
                if piece.area_eighths() != 0 {
                    traps.push(piece);
                }
            }
        }
        // The pieces of one trapezoid come out in order and the trapezoids were in order, but the
        // two interleave: a trapezoid split at its crossing follows one that was not split at all.
        // Sorting restores the order the type promises.
        traps.sort_unstable_by_key(|t| (t.x0, t.x1, t.lo0));
        OctRegion { traps }
    }

    /// The length of the region's boundary, exactly, holes included.
    ///
    /// Not the sum of the trapezoids' perimeters: where two of them abut, the side they share is
    /// inside the region and is not boundary.
    pub fn perimeter(&self) -> Perimeter {
        let mut p = Perimeter::default();
        for (a, b) in boundary(&self.traps) {
            let (dx, dy) = (a.0.abs_diff(b.0), a.1.abs_diff(b.1));
            if dx == 0 || dy == 0 {
                p.orthogonal += u128::from(dx + dy);
            } else {
                // Octilinear, so a sloped edge crosses as far across as it does up.
                p.diagonal += u128::from(dx);
            }
        }
        p
    }

    /// This region with `other` taken out of it.
    ///
    /// Both are already in half units, so this goes through the sweep without the doubling that
    /// [`boolean_oct`] does on the way in. What that costs is a condition on the operands - every
    /// diagonal's intercept must be even, or two of opposite slope would cross at a quarter unit -
    /// which holds for anything this engine produced and is asserted where the operands are read.
    pub fn without(&self, other: &OctRegion) -> OctRegion {
        swept_in_halves(&outlines(&self.traps), &outlines(&other.traps), BoolOp::Not)
    }

    /// Every point within `by` database units of the region in both axes: the region summed with
    /// a box reaching `by` on every side.
    ///
    /// A sum with a box distributes over a union, so each trapezoid is summed on its own and the
    /// results are unioned - which is what the rectilinear engine does with its rectangles, for
    /// the same reason. A trapezoid with vertical sides is convex and a box is convex, so the sum
    /// of the two is the convex hull of the sixteen pairwise sums of their corners.
    pub fn grown(&self, by: u64) -> OctRegion {
        if by == 0 || self.traps.is_empty() {
            // An early-out and not a correctness guard, which a mutation pass says by surviving
            // its removal: a reach of zero makes the sum of a trapezoid with a point the
            // trapezoid itself, and a union of the decomposition is the region. Kept for what it
            // saves and for parity with the rectilinear engine, not for what it prevents.
            return self.clone();
        }
        self.grown_with(halves(by))
    }

    /// The region summed with the box reaching `r` on every side, `r` in half database units.
    fn grown_with(&self, r: Half) -> OctRegion {
        if self.traps.is_empty() {
            return self.clone();
        }
        let polys: Vec<Vec<Pt>> = self.traps.iter().map(|t| summed_with(t, r)).collect();
        swept_in_halves(&polys, &[], BoolOp::Or)
    }

    /// The points of the region at least `by` from anything outside it, in both axes. `by` comes
    /// off each side, so what survives is what is more than `2 * by` across; a part exactly that
    /// wide vanishes with the rest.
    ///
    /// Erosion does not distribute over a union, so it is taken the way it is defined: the
    /// complement, grown, complemented again, within a box wide enough that the outside world
    /// cannot reach in. The box contributes only horizontal and vertical edges, so its own
    /// coordinates need no parity.
    pub fn shrunk(&self, by: u64) -> OctRegion {
        if by == 0 || self.traps.is_empty() {
            return self.clone();
        }
        self.shrunk_with(halves(by))
    }

    /// Where the box reaching `r` on every side fits entirely inside the region, which is erosion
    /// by it. `r` is in half database units.
    ///
    /// Taken the way erosion is defined, because it does not distribute over a union: the
    /// complement, grown by the *reflected* box, complemented again, inside a box wide enough
    /// that the outside world cannot reach in.
    fn shrunk_with(&self, r: Half) -> OctRegion {
        let Some(b) = self.bbox_halves() else {
            return OctRegion::default();
        };
        // A margin rather than a requirement, which a mutation pass says by surviving its
        // removal. The only way the universe's own edge could reach the region is by growing
        // inward from it, and that reaches `margin - reach` outside the region's box - so at
        // `margin == reach` it stops exactly *on* the box, a set of no area, and the region is
        // not wrongly eroded either way. One whole unit is kept for parity with the rectilinear
        // engine, which takes `by + 1` for the same non-reason.
        let margin = r.saturating_add(2);
        let universe = vec![vec![
            (
                b.min.x.saturating_sub(margin),
                b.min.y.saturating_sub(margin),
            ),
            (
                b.max.x.saturating_add(margin),
                b.min.y.saturating_sub(margin),
            ),
            (
                b.max.x.saturating_add(margin),
                b.max.y.saturating_add(margin),
            ),
            (
                b.min.x.saturating_sub(margin),
                b.max.y.saturating_add(margin),
            ),
        ]];
        let outside = swept_in_halves(&universe, &outlines(&self.traps), BoolOp::Not);
        // No reflection: the box is centred, so it is its own reflection. The rectilinear engine
        // has to reflect because its box is anchored at a corner, and it has to be anchored there
        // because that engine works in whole units, where a box of odd side has no integral half.
        let reaching_in = outside.grown_with(r);
        swept_in_halves(&universe, &outlines(&reaching_in.traps), BoolOp::Not)
    }

    /// [`shrunk`](OctRegion::shrunk) and then [`grown`](OctRegion::grown) by the same amount: what
    /// is more than `2 * by` across in both axes comes back whole, and what is not is gone.
    ///
    /// This is how a sliver is told from a difference that matters, and it is the one step the
    /// engine could not take until now.
    pub fn opened(&self, by: u64) -> OctRegion {
        self.shrunk(by).grown(by)
    }

    /// The part of the region that can hold a `width` by `width` box: what is at least `width`
    /// across in both directions, with everything narrower gone and everything wide enough
    /// returned exactly as it was.
    ///
    /// A box and not a radius, as in the rectilinear engine and for the same reason: a radius
    /// takes the same amount off each side, so it can only ever express an even width and cannot
    /// say "narrower than seven". `width` of 0 or 1 is no rule and returns the region.
    ///
    /// By `width - 1` and not `width`, also as there. A region is an area and not a set of
    /// points, so the positions a box of exactly the region's own width can sit in are a line of
    /// no area and would be lost; one less leaves a sliver of area where the box fits and none
    /// where it does not, and the dilation puts the `width - 1` back.
    pub fn at_least_wide(&self, width: u64) -> OctRegion {
        if width <= 1 || self.traps.is_empty() {
            // The `1` is an early-out and a statement of the contract, not a correctness guard,
            // which a mutation pass says by surviving its removal: a box of reach zero is a point,
            // and eroding then dilating by a point is the region back again - at the cost of two
            // sweeps to learn nothing.
            return self.clone();
        }
        // In half units a box of side `width - 1` whole units is `2 * (width - 1)` halves, which
        // is even whatever `width` is - so a *centred* box of reach `width - 1` halves says it
        // exactly, and the corner anchoring the rectilinear engine needs here is not needed.
        // Doubling is what buys that: it is the odd side in whole units that has no integral half,
        // and there are no odd sides in halves.
        //
        // A mutation pass is what established this. Swapping the corner box for the centred one
        // survived every test, and the reason it did is the better fact: an opening does not care
        // where its box sits, since translating the box shifts the erosion one way and the
        // dilation shifts it back. So the corner box and the type that carried it are gone.
        //
        // Written as the halving of a side and not as the reach directly, because `halves` caps
        // its argument in whole units and the cap belongs on the width the caller asked for. A
        // reach handed straight in would read as no conversion at all, which is the one place
        // these units are easy to confuse.
        let step = halves(width - 1) / 2;
        self.shrunk_with(step).grown_with(step)
    }

    /// Where the region is narrower than `width`, which is the width rule: the parts a `width` by
    /// `width` box does not fit in. Empty when the rule holds everywhere.
    ///
    /// This is the rule no rectilinear engine can answer on octilinear data, and the answer is
    /// not a surprise once seen: a diamond is narrow at its tips, however wide it is across the
    /// middle, so a width rule finds four pieces there.
    ///
    /// One property of it is worth stating because it reads as a bug until it is derived. The box
    /// is axis-aligned, so on a bar at forty-five degrees the rule answers about the bar's
    /// **vertical** extent `d` and not its perpendicular width, which is smaller by a factor of
    /// root two. For a box of side `s` the quantity `y - x` spans `2s`, and the bar confines it to
    /// an interval of length `d`, so the box fits with room to move exactly when `2 * s < d`.
    /// A reviewer of this rule mislabelled those two widths, which is why the distinction is
    /// written here rather than left in a test.
    pub fn narrower_than(&self, width: u64) -> OctRegion {
        if width <= 1 || self.traps.is_empty() {
            return OctRegion::default();
        }
        self.without(&self.at_least_wide(width))
    }

    /// Where the gaps inside `within` are narrower than `space`, which is the spacing rule.
    ///
    /// `within` is in whole database units and says where the world ends, which the rule needs:
    /// outside any shape the gap is infinite and no spacing rule can be broken there. The gap
    /// against the edge of `within` is as wide as whatever lies beyond it, which is not known
    /// here, so what is judged there is the gap as that edge leaves it.
    pub fn gaps_narrower_than(&self, space: u64, within: &Rect) -> Option<OctRegion> {
        if space <= 1 || within.min.x >= within.max.x || within.min.y >= within.max.y {
            return Some(OctRegion::default());
        }
        // The box is clamped to what the engine can hold, and here - unlike in `clipped` - that
        // can change the answer: there a box only *selects* geometry, while here the box **is**
        // the universe and its interior is the answer, so moving a side invents a gap at the new
        // one. A review measured six thousand square units of spacing violation that the caller's
        // own box did not contain.
        //
        // Refusing outright would be worse than the bug, though, because
        // `Rect { i64::MIN ..= i64::MAX }` is how a caller says "no edge" and both engines answer
        // it correctly. So the clamp stays and what is checked is whether it can be *seen*.
        //
        // It can only be seen near a side it moved. A point survives `at_least_wide(w)` when some
        // box of side `w - 1` containing it fits in the set, so the answer at a point depends only
        // on the set within `w - 1` of it; moving a boundary therefore changes the answer only
        // within `space - 1` of the side that moved.
        //
        // Two conditions, and the second is what makes the first sufficient - a review caught that
        // the first alone is not:
        //
        // (a) the region's own box clears every moved side by `space - 1`, so the strip beside a
        //     moved side is pure gap; and
        // (b) the clamped universe is at least `space - 1` across in **both** axes.
        //
        // (a) alone does not finish the argument, because whether a box of side `space - 1` *fits*
        // in that strip is a question about the universe's extent in the *perpendicular* axis,
        // which the region's position says nothing about. A universe thinner than the rule is
        // narrow everywhere, so the strip is reported in *both* universes - and the two reports
        // then differ exactly where the universes do. Measured: a window three units across in `y`
        // reported a strip out to `i64::MAX` truly and only out to the bound after the clamp,
        // seven eighths of the violation dropped. Nor is that shape a curiosity: it is what a
        // tiled walk produces at the edge of a band.
        //
        // (b) is checked even when the region is empty, where (a) has nothing to say and the whole
        // universe is the gap.
        let box_ = doubled(within);
        // A clearance of `space - 1` whole units, in halves, and **exact**: `halves` saturates,
        // which is right for a reach - an offset that cannot overflow - and wrong for a
        // *threshold*, because saturating a threshold makes the test weaker. A universe narrower
        // than the rule could then satisfy (b) and the clamp would be accepted where it lies. In
        // 128 bits there is no saturation to reason about: a rule wider than the coordinate range
        // simply fails both conditions, which is what it should do, since such a rule is satisfied
        // nowhere and so the whole gap is narrow and the clamp always matters.
        let clear = i128::from(space - 1) * 2;
        let moved = [
            within.min.x < -MAX_OCT_COORD,
            within.min.y < -MAX_OCT_COORD,
            within.max.x > MAX_OCT_COORD,
            within.max.y > MAX_OCT_COORD,
        ];
        if moved.iter().any(|&m| m) {
            if i128::from(box_.2 - box_.0) < clear || i128::from(box_.3 - box_.1) < clear {
                return None;
            }
            if let Some(b) = self.bbox_halves() {
                let clearances = [
                    b.min.x - box_.0,
                    b.min.y - box_.1,
                    box_.2 - b.max.x,
                    box_.3 - b.max.y,
                ];
                if moved
                    .iter()
                    .zip(clearances)
                    .any(|(&m, clearance)| m && i128::from(clearance) < clear)
                {
                    return None;
                }
            }
        }
        let universe = vec![vec![
            (box_.0, box_.1),
            (box_.2, box_.1),
            (box_.2, box_.3),
            (box_.0, box_.3),
        ]];
        // Clipped first as an optimisation and not for correctness, which a mutation pass says by
        // surviving its removal: `within` minus the region is the same set whether or not the
        // region was cut to `within` beforehand, since what lies outside cannot meet it. It is
        // kept because a cut is cheaper than the edges it saves the sweep.
        let mine = self.clipped(within);
        let gap = swept_in_halves(&universe, &outlines(&mine.traps), BoolOp::Not);
        // No clip afterwards: the gap is already the complement taken inside `within`, and
        // narrowing it can only return part of what it was given.
        Some(gap.narrower_than(space))
    }

    /// Where this region is not covered by `other` with `by` to spare all round, which is the
    /// enclosure rule. Empty when every part of it is that far inside `other`.
    pub fn not_enclosed_by(&self, other: &OctRegion, by: u64) -> OctRegion {
        self.without(&other.shrunk(by))
    }

    /// The region moved by `(dx, dy)` database units, which changes no area and no boundary, or
    /// `None` when that would carry it past [`MAX_OCT_COORD`].
    ///
    /// Exact, and the only transform of an octilinear region that is: a turn by a right angle
    /// would have to be re-swept, because a decomposition into trapezoids with *vertical* sides
    /// is not one when the sides are horizontal.
    ///
    /// `None` rather than a region at the bound, because this is the one operation here that could
    /// **manufacture** an operand the engine refuses to be given. `boolean_oct` rejects a
    /// coordinate past the bound at the input; a review found that two translations by legal
    /// offsets put a legal region at twice it, after which the next operation overflowed - a panic
    /// in debug and, in release, the wrong slab ordering and wrong area that this engine states a
    /// bound in order to avoid. Clamping the coordinates would move geometry to somewhere it is
    /// not, which is worse than refusing to move it at all.
    pub fn translated(&self, by: Point) -> Option<OctRegion> {
        let Some(b) = self.bbox_halves() else {
            // Nothing to move, and nowhere it could go wrong.
            return Some(self.clone());
        };
        if !in_range(by.x) || !in_range(by.y) {
            return None;
        }
        let (dx, dy) = (by.x * 2, by.y * 2);
        // The bound is on whole units and these are halves, so the box has to stay inside twice
        // it. Checked on the box rather than on every trapezoid, which is the same question: the
        // box is where the extremes are.
        let limit = 2 * MAX_OCT_COORD;
        for v in [b.min.x + dx, b.max.x + dx, b.min.y + dy, b.max.y + dy] {
            if !(-limit..=limit).contains(&v) {
                return None;
            }
        }
        Some(OctRegion {
            traps: self
                .traps
                .iter()
                .map(|t| Trapezoid {
                    x0: t.x0.saturating_add(dx),
                    x1: t.x1.saturating_add(dx),
                    lo0: t.lo0.saturating_add(dy),
                    hi0: t.hi0.saturating_add(dy),
                    lo1: t.lo1.saturating_add(dy),
                    hi1: t.hi1.saturating_add(dy),
                })
                .collect(),
        })
    }

    /// The region under a placement transform, or `None` when the transform is one this grid
    /// cannot hold exactly or the result would leave the engine's range.
    ///
    /// Taken: a quarter turn, a mirror about the x axis, a whole magnification of one or more, and
    /// a whole displacement - the same set [`crate::Region::transformed`] takes, and for the same
    /// reason. Each of them carries a forty-five degree edge onto a forty-five degree edge and a
    /// half unit onto a half unit, so the answer is exact. Anything else is refused rather than
    /// approximated: a turn that is not a multiple of a quarter has no answer on this grid - an
    /// eighth of one carries a region onto a diamond, and the nearest region to a diamond is not
    /// the diamond - and a magnification of a half would put a vertex that sits on a half unit
    /// onto a quarter of one.
    ///
    /// **This cannot be done trapezoid by trapezoid**, which is why it is the one operation the
    /// rectilinear engine had and this one did not. The representation is trapezoids with
    /// *vertical* sides, and a quarter turn makes those horizontal; the turned shape is a region
    /// all the same, but not that list of trapezoids. So the outlines are turned and handed back
    /// to the sweep, which is the same route [`grown`](OctRegion::grown) takes and it restores the
    /// invariant rather than asserting it.
    ///
    /// The range is checked the way [`translated`](OctRegion::translated) checks it and refuses for
    /// the reason recorded there: a magnification multiplies the coordinates, so a legal region can
    /// be carried past the bound, and a region past the bound makes the *next* operation order a
    /// slab's lines wrongly and report a wrong area without failing. Clamping would move geometry
    /// to somewhere it is not, which is worse than declining to move it.
    pub fn transformed(&self, t: &Transform) -> Option<OctRegion> {
        let quadrant = right_angle_turns(t.rotation_deg)?;
        let whole = |v: f64| (v.fract() == 0.0 && v.abs() < 1e18).then_some(i128::from(v as i64));
        let magnification = whole(t.magnification).filter(|m| *m >= 1)?;
        let (dx, dy) = (whole(t.dx)?, whole(t.dy)?);
        // The outlines are in halves, so the displacement is doubled with them.
        let (dx, dy) = (dx * 2, dy * 2);
        let limit = i128::from(2 * MAX_OCT_COORD);
        let mut moved: Vec<Vec<Pt>> = Vec::with_capacity(self.traps.len());
        for ring in outlines(&self.traps) {
            let mut out: Vec<Pt> = Vec::with_capacity(ring.len());
            for (x, y) in ring {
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
                let (x, y) = (x + dx, y + dy);
                if !(-limit..=limit).contains(&x) || !(-limit..=limit).contains(&y) {
                    return None;
                }
                out.push((x as Half, y as Half));
            }
            moved.push(out);
        }
        // Back through the sweep, so the result is trapezoids with vertical sides again, disjoint
        // and in order, merged where a turn left two of them abutting.
        Some(swept_in_halves(&moved, &[], BoolOp::Or))
    }

    /// The region on the **whole-unit** grid: polygons containing it when
    /// [`Rounding::Outward`], and contained by it when [`Rounding::Inward`].
    ///
    /// For writing the region to a file, which is the only reason to want it. A file's coordinates
    /// are integers in its own database unit and a vertex of this region can sit on a half unit -
    /// that is the point of the engine - so a file either moves such a vertex or does not hold the
    /// region. This moves it, in a stated direction, and a caller that writes **both** answers has
    /// written the exact region between them. Where the region is already on whole units the two
    /// are the same thing and there is nothing to say, which is the common case: a half unit needs
    /// two diagonals of *opposite* slope to cross, so a difference made by moving a parallel edge,
    /// or by an even displacement, has none.
    ///
    /// **What moves is the vertical sides, and nothing else.** Each sloped side is taken as a line
    /// and the line is left where it is: a trapezoid's vertices satisfy a parity relation that
    /// makes every intercept even, so `lower` and `upper` never change one - measured over every
    /// fixture and three thousand random pairs, not argued. The sides then slide along those fixed
    /// lines to the nearest whole unit outward or inward. An earlier version of this rounded the
    /// six **bounds** separately, which moves a side's two ends by different amounts and leaves the
    /// edge at some angle that is not a multiple of forty-five: the answer was then outside what
    /// either engine will read, so this tool could not compare the file it had just written. The
    /// rounding of the intercepts is kept all the same, because it is what guarantees the values
    /// are even and the halving below exact.
    ///
    /// A polygon per part and not a merged outline. Within one trapezoid the top and bottom lines
    /// do not cross *inside* it, so following each is safe; across a whole region it would not be,
    /// since a line of slope `+1` at intercept `a` and one of slope `-1` at `b` cross on the
    /// whole-unit grid only when `a + b` is even and nothing makes the parities agree. Per
    /// trapezoid the property is immediate as well - a union of supersets is a superset and a union
    /// of subsets is a subset - and it needs no stitching.
    ///
    /// **An apex costs one extra part.** A trapezoid narrowing to a point has its top and bottom
    /// meeting at one end, so sliding that side *outward* carries the top below the bottom. Such a
    /// part is written as two: the trapezoid up to the last whole unit before the apex, along the
    /// same unmoved lines, and a box one unit wide over the apex itself. Taking the whole part's
    /// bounding box instead - which is what the first version of this did - is a superset too, and
    /// a measured **two times** the area on a wedge a thousand units long, because `crossed` says
    /// only that the apex is within half a unit of the end and says nothing about how wide the part
    /// is. A rectangle twice the size of the triangle it stands for is not a difference anyone
    /// should be shown.
    ///
    /// Two parts can come out **identical**, 32 times in a sweep of three thousand random pairs,
    /// where two trapezoids round onto the same rectangle. They are left in. The outward parts
    /// already overlap on purpose, so a reader of this file is taking a union either way and a
    /// repeated record changes nothing in it; removing them would need the whole answer in hand,
    /// which the caller that streams it does not have.
    ///
    /// What the pair costs, stated because it is visible in the file: the outward parts **overlap**
    /// where they grew into each other, so a reader takes their union and not their sum, which is
    /// what a layout reader does with geometry anyway. And two trapezoids meeting at an odd half
    /// unit both retreat from it inward, so the subset can carry a one-unit slit where the region is
    /// solid; that slit is part of the band the pair exists to show, and the superset has none.
    ///
    /// The error is **at the ends**, not everywhere: a sloped side is exactly where it was, and
    /// each vertical side and each apex box is within one whole unit of the exact one. The exact
    /// area therefore belongs in a report, which can hold it, rather than in a file, which cannot.
    pub fn rounded(&self, how: Rounding) -> Vec<Polygon> {
        let outward = how == Rounding::Outward;
        // In halves, a whole unit is an even value. "Down" is the greatest even value at or below,
        // "up" the least at or above.
        let down = |v: Half| v - v.rem_euclid(2);
        let up = |v: Half| v + (2 - v.rem_euclid(2)) % 2;
        let lower = |v: Half| if outward { down(v) } else { up(v) };
        let upper = |v: Half| if outward { up(v) } else { down(v) };
        // A part of the answer, from bounds already on whole units. Counter-clockwise, and a
        // degenerate side gives a triangle rather than a four-point polygon with a repeated point,
        // which is what the formats expect.
        let part = |x0: Half, x1: Half, lo0: Half, hi0: Half, lo1: Half, hi1: Half| {
            if x1 <= x0 {
                return None;
            }
            // Not a branch, because it cannot be taken, and a branch that cannot be taken is a
            // case a reader has to account for and a mutation nothing catches. Each caller has its
            // own reason: the uncrossed one has a non-negative gap at both ends because `crossed`
            // is false; the kept part has one because at most one end can be an apex, which is
            // proved where `crossed` is computed; and the box is built from a `min` and a `max`,
            // so its low side cannot be above its high one. Measured at zero as well, over 35,076
            // trapezoids from the fixtures and three thousand random pairs, each swept, clipped
            // and turned - but the proof is the reason and the count is the check on it.
            debug_assert!(
                hi0 >= lo0 && hi1 >= lo1,
                "a part was inverted: x {x0}..{x1}, lo {lo0}..{lo1}, hi {hi0}..{hi1}"
            );
            let whole = |v: Half| v / 2;
            let mut points = vec![Point::new(whole(x0), whole(lo0))];
            points.push(Point::new(whole(x1), whole(lo1)));
            if hi1 != lo1 {
                points.push(Point::new(whole(x1), whole(hi1)));
            }
            if hi0 != lo0 {
                points.push(Point::new(whole(x0), whole(hi0)));
            }
            Some(Polygon { points })
        };
        let mut out = Vec::with_capacity(self.traps.len());
        for t in &self.traps {
            // Each side as a line, exactly: the run divides the rise because the side came from a
            // slope of -1, 0 or 1. The intercepts are rounded, which changes nothing - they are
            // already even - and makes that fact local rather than something to remember.
            let bottom = Lin::through(t.x0, t.lo0, t.x1, t.lo1);
            let top = Lin::through(t.x0, t.hi0, t.x1, t.hi1);
            let bottom = Lin {
                m: bottom.m,
                c: lower(bottom.c),
            };
            let top = Lin {
                m: top.m,
                c: upper(top.c),
            };
            let x0 = lower(t.x0);
            let x1 = upper(t.x1);
            // **At most one end can be an apex**, which is a proof and not a measurement, and the
            // two things below rest on it. The gap `top(x) - bottom(x)` is linear, and a
            // trapezoid gives it as non-negative at `t.x0` and at `t.x1`; since
            // `x0 <= t.x0 <= t.x1 <= x1`, a gap negative at *both* `x0` and `x1` would be negative
            // across the whole of `[x0, x1]` and so at `t.x0` too, which contradicts the
            // trapezoid. So the first comparison decides which end it is, and the box below needs
            // to cover one end only.
            //
            // Whether sliding the far side outward carries the lines past each other. Inward it
            // cannot: the sides move *inward*, so the lines are read strictly inside the range
            // where the part had them, and `top - bottom` is linear and not negative at either end
            // of that range. Measured as well as argued - 628 of 3,000 random pairs cross outward
            // and none crosses inward - and the branch for it was removed rather than left to look
            // like a case that happens.
            let crossed = top.at(x1) < bottom.at(x1) || top.at(x0) < bottom.at(x0);
            if !crossed {
                out.extend(part(
                    x0,
                    x1,
                    bottom.at(x0),
                    top.at(x0),
                    bottom.at(x1),
                    top.at(x1),
                ));
                continue;
            }
            // The apex end, to the last whole unit before it, along the same lines; then one unit
            // of box over the apex itself. Which end the apex is at follows from which comparison
            // failed.
            let apex_right = top.at(x1) < bottom.at(x1);
            let (keep, cut) = if apex_right {
                (down(t.x1), up(t.x1))
            } else {
                (up(t.x0), down(t.x0))
            };
            if apex_right && keep > x0 {
                out.extend(part(
                    x0,
                    keep,
                    bottom.at(x0),
                    top.at(x0),
                    bottom.at(keep),
                    top.at(keep),
                ));
            } else if !apex_right && keep < x1 {
                out.extend(part(
                    keep,
                    x1,
                    bottom.at(keep),
                    top.at(keep),
                    bottom.at(x1),
                    top.at(x1),
                ));
            }
            // The box over the apex: the lines are monotone, so their extremes over the box's span
            // are at its ends, and taking the lower of the two bottoms and the upper of the two
            // tops holds whatever the part had there.
            // `keep` can fall outside the rounded range when the part is narrow, and then the
            // box takes the whole of it. Clamping it against `cut` as well would be dead: with
            // the apex on the right `keep < cut` always holds, and on the left `cut < keep`, so a
            // clamp there would only tell a reader to wonder when it fires.
            let (bx0, bx1) = if apex_right {
                (keep.max(x0), cut)
            } else {
                (cut, keep.min(x1))
            };
            // Its own span and nothing else, which is safe because only one end is an apex: the
            // interval the box has to cover is `[keep, t.x1]` or `[t.x0, keep]`, and a monotone
            // line's extremes over it are among the four values at the box's ends. An earlier
            // version added the lines' values at the trapezoid's *far* end as well, which made the
            // box as tall as the whole trapezoid:
            // one unit wide by the full height, so the false area grew with the height instead of
            // staying at the apex. On a holed fixture a hundred times the size that was 24,006
            // eighths of area the difference does not have, where the apex needs 6. The comment
            // above was already right and the code did not follow it, which is the whole of the
            // fault.
            let ys = [bottom.at(bx0), bottom.at(bx1), top.at(bx0), top.at(bx1)];
            let (lo, hi) = (
                lower(*ys.iter().min().unwrap()),
                upper(*ys.iter().max().unwrap()),
            );
            out.extend(part(bx0, bx1, lo, hi, lo, hi));
        }
        out
    }
}

/// Where a trapezoid's lower and upper boundary sit at `x`, scaled by `span` so two of these can
/// be compared without dividing.
///
/// Both boundaries are straight over the trapezoid's own range, so this is linear interpolation,
/// kept exact by multiplying through by the range rather than dividing by it.
fn edges_at(t: &Trapezoid, x: Half, span: Half) -> (i128, i128) {
    let own = i128::from(t.x1 - t.x0);
    let scale = i128::from(span);
    if own == 0 {
        // A degenerate column: both sides sit at the same x, so the boundaries are its own.
        return (i128::from(t.lo0) * scale, i128::from(t.hi0) * scale);
    }
    let dx = i128::from(x - t.x0);
    let lo = i128::from(t.lo0) * (own - dx) + i128::from(t.lo1) * dx;
    let hi = i128::from(t.hi0) * (own - dx) + i128::from(t.hi1) * dx;
    (lo * scale / own, hi * scale / own)
}

/// Whether two trapezoids of one region meet, closures included.
///
/// See [`OctRegion::components`] for why the two ends of the shared range are enough.
fn touching(a: &Trapezoid, b: &Trapezoid) -> bool {
    let xa = a.x0.max(b.x0);
    let xb = a.x1.min(b.x1);
    if xa > xb {
        return false;
    }
    // One scale for both sides of the comparison, so neither interpolation is rounded before the
    // other is read.
    let span = (a.x1 - a.x0).max(b.x1 - b.x0).max(1);
    [xa, xb].into_iter().any(|x| {
        let (alo, ahi) = edges_at(a, x, span);
        let (blo, bhi) = edges_at(b, x, span);
        alo <= bhi && blo <= ahi
    })
}

/// Whether a whole-unit coordinate is one the engine can hold doubled.
fn in_range(v: Coord) -> bool {
    (-MAX_OCT_COORD..=MAX_OCT_COORD).contains(&v)
}

/// `to` in half database units, clamped to what the engine can hold doubled.
///
/// The clamp means different things to its two callers and the difference is not cosmetic, so it
/// is stated here rather than claimed once for both. For [`OctRegion::clipped`] it is
/// answer-preserving: a box there only *selects* geometry, and no trapezoid lies outside the
/// bound, so the part of a box beyond it holds nothing to cut. For
/// [`OctRegion::gaps_narrower_than`] it is **not**: the box there is the universe and its interior
/// is the answer, so a moved side invents a gap. That caller checks whether the move can be seen
/// before it trusts the result.
fn doubled(to: &Rect) -> (Half, Half, Half, Half) {
    let double = |v: Coord| v.clamp(-MAX_OCT_COORD, MAX_OCT_COORD) * 2;
    (
        double(to.min.x),
        double(to.min.y),
        double(to.max.x),
        double(to.max.y),
    )
}

/// `n` whole database units in half ones: twice it, and even.
///
/// Even is the whole point. A translation by `(dx, dy)` moves the intercept of a line of slope `m`
/// by `dy - m * dx`, so an odd offset would make a diagonal's intercept odd - and two diagonals of
/// opposite slope whose intercepts differ in parity cross at a *quarter* unit, which half units
/// cannot hold. Doubling keeps every offset even whatever it was.
///
/// One cap, in one unit: the result stays inside the half-unit range, which is [`MAX_OCT_COORD`]
/// doubled. A rule wider than the coordinate range refuses everything either way, so nothing is
/// given up, and saturating at [`Half::MAX`] would not do because it is odd.
///
/// A review found this cap stated twice and in two units - a thousand billion here, and
/// [`MAX_OCT_COORD`] in the width rule, where a *whole*-unit bound was being applied to a
/// *half*-unit reach. It is one function and one bound now, and each caller names the quantity it
/// is asking for rather than leaving this to mean three things.
fn halves(n: u64) -> Half {
    Half::try_from(n)
        .unwrap_or(MAX_OCT_COORD)
        .min(MAX_OCT_COORD)
        * 2
}

/// Each trapezoid as a closed outline in half units, anticlockwise.
///
/// A degenerate side repeats a point, which costs nothing: the sweep drops an edge of no width,
/// and so does the one from a repeated point.
fn outlines(traps: &[Trapezoid]) -> Vec<Vec<Pt>> {
    traps
        .iter()
        .map(|t| vec![(t.x0, t.lo0), (t.x1, t.lo1), (t.x1, t.hi1), (t.x0, t.hi0)])
        .collect()
}

/// One trapezoid summed with the box reaching `r` on every side, as a closed outline.
///
/// A trapezoid with vertical sides is convex and a box is convex, so the sum of the two is the
/// convex hull of the sixteen pairwise sums of their corners.
fn summed_with(t: &Trapezoid, r: Half) -> Vec<Pt> {
    let mut pts = Vec::with_capacity(16);
    for (x, y) in [(t.x0, t.lo0), (t.x0, t.hi0), (t.x1, t.lo1), (t.x1, t.hi1)] {
        for (dx, dy) in [(-r, -r), (-r, r), (r, -r), (r, r)] {
            pts.push((x.saturating_add(dx), y.saturating_add(dy)));
        }
    }
    hull(&mut pts)
}

/// The convex hull of `pts`, with no point where the boundary runs straight.
///
/// Andrew's monotone chain. The cross products are taken in 128 bits, so a coordinate difference
/// that would overflow 64 cannot make the hull wrong.
///
/// Collinear points are dropped, which is the same promise [`OctRegion::rings`] makes of an
/// outline - and keeping them would be *equivalent*, which a mutation pass says by surviving. An
/// extra vertex on a straight edge splits one edge into two collinear ones, which adds an abscissa
/// to the sweep and nothing else: the two slabs either side of it have the same bounding lines, and
/// [`sweep`] merges a run of those into one trapezoid. So the hull's own tidiness never reaches a
/// result. It is kept because it is what the shape is, and because an operand with no redundant
/// vertex is cheaper to sweep.
///
/// No guard for fewer than three points, because there cannot be: the only caller offsets a
/// trapezoid's corners by the four corners of a box, and those four are distinct and not collinear
/// for any box a rule here asks for - a rule of zero returns before it reaches this.
fn hull(pts: &mut Vec<Pt>) -> Vec<Pt> {
    pts.sort_unstable();
    pts.dedup();
    let turn = |o: Pt, a: Pt, b: Pt| -> i128 {
        (i128::from(a.0) - i128::from(o.0)) * (i128::from(b.1) - i128::from(o.1))
            - (i128::from(a.1) - i128::from(o.1)) * (i128::from(b.0) - i128::from(o.0))
    };
    let chain = |ordered: &mut dyn Iterator<Item = Pt>| -> Vec<Pt> {
        let mut side: Vec<Pt> = Vec::new();
        for p in ordered {
            while side.len() >= 2 && turn(side[side.len() - 2], side[side.len() - 1], p) <= 0 {
                side.pop();
            }
            side.push(p);
        }
        side.pop();
        side
    };
    let mut out = chain(&mut pts.iter().copied());
    out.extend(chain(&mut pts.iter().rev().copied()));
    out
}

/// The sweep over operands that are **already in half units**, which [`boolean_oct`] cannot take.
///
/// Every operand here is built by this module out of a result of the sweep, so it is octilinear by
/// construction and an edge at another angle is a fault rather than an input - which is why this
/// cannot fail where [`boolean_oct`] returns a [`BooleanError`].
///
/// What it does require, and what the doubling was quietly providing: **every diagonal edge's
/// intercept must be even**. A crossing of `y = x + p` and `y = -x + q` is at `x = (q - p) / 2`,
/// an integer only when the two intercepts agree in parity, and half of an odd difference is a
/// quarter unit that this engine cannot hold. It holds here because a trapezoid's sides lie on
/// lines that came from whole-unit operands, where [`line_through`] makes every intercept even,
/// and because every offset [`reach`] produces is even. Horizontal and vertical edges are
/// unconstrained: a horizontal only ever meets a diagonal, and it meets it at an integer whatever
/// its own height.
///
/// `tests/oct.rs` holds that invariant over the corpora, from the public surface, which is where it
/// can actually fail.
fn swept_in_halves(a: &[Vec<Pt>], b: &[Vec<Pt>], op: BoolOp) -> OctRegion {
    let (ea, eb) = (edges_of_halves(a), edges_of_halves(b));
    sweep(&ea, &eb, op)
}

fn edges_of_halves(polys: &[Vec<Pt>]) -> Vec<Edge> {
    let mut out = Vec::new();
    for (i, pts) in polys.iter().enumerate() {
        for j in 0..pts.len() {
            let (s, e) = (pts[j], pts[(j + 1) % pts.len()]);
            let (dx, dy) = (e.0 - s.0, e.1 - s.1);
            if dx == 0 {
                // Vertical, or a repeated point from a degenerate side. Neither crosses a slab.
                continue;
            }
            let m = match dy {
                0 => 0,
                _ if dy == dx => 1,
                _ if dy == -dx => -1,
                // Every operand here was made by this module out of a result of the sweep, so an
                // edge at another angle is a fault in this file and not an input - which is the
                // same thing the rectilinear engine's `union_of` says with `expect`.
                _ => panic!("an edge of ({dx}, {dy}), which this module cannot have made"),
            };
            // Asserted rather than argued, and in release as well as debug, because what it
            // stands between is not a crash but a silently wrong area: two diagonals whose
            // intercepts differ in parity cross at a quarter unit, and the sweep would take the
            // integer division of that without complaint.
            assert!(
                m == 0 || (s.1 - m * s.0) % 2 == 0,
                "a diagonal of intercept {} is odd, so it could cross another at a quarter unit",
                s.1 - m * s.0
            );
            out.push(Edge {
                x0: s.0.min(e.0),
                x1: s.0.max(e.0),
                line: Lin {
                    m,
                    c: s.1 - m * s.0,
                },
                poly: u32::try_from(i).unwrap_or(u32::MAX),
            });
        }
    }
    out
}

/// A point in half database units.
type Pt = (Half, Half);

/// The line an edge lies on, which is what decides whether two edges can overlap at all.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Line {
    Vertical(Half),
    Sloped { m: Half, c: Half },
}

impl Line {
    fn of(a: Pt, b: Pt) -> Line {
        if a.0 == b.0 {
            return Line::Vertical(a.0);
        }
        // Exact: a trapezoid's sloped side came from a line of slope -1, 0 or 1, so the rise is
        // that slope times the run.
        let m = (b.1 - a.1) / (b.0 - a.0);
        Line::Sloped {
            m,
            c: a.1 - m * a.0,
        }
    }

    /// Where a point sits along the line: the coordinate that varies.
    fn param(self, p: Pt) -> Half {
        match self {
            Line::Vertical(_) => p.1,
            Line::Sloped { .. } => p.0,
        }
    }

    fn point(self, v: Half) -> Pt {
        match self {
            Line::Vertical(x) => (x, v),
            Line::Sloped { m, c } => (v, m * v + c),
        }
    }

    fn holds(self, p: Pt) -> bool {
        match self {
            Line::Vertical(x) => p.0 == x,
            Line::Sloped { m, c } => p.1 == m * p.0 + c,
        }
    }
}

/// Splits every edge wherever another edge's endpoint lies on it, so a ring never has to turn in
/// the middle of one.
///
/// [`boundary`] already cuts the edges of one line against each other, which is what the
/// cancelling needs. This is the other half: a corner where the region pinches to a point can put
/// the endpoint of a *sloped* edge inside a vertical one, and nothing on the vertical line knows
/// about it. The length is unaffected, so only the outline needs this.
fn split_at_vertices(edges: Vec<(Pt, Pt)>) -> Vec<(Pt, Pt)> {
    let verts: BTreeSet<Pt> = edges.iter().flat_map(|&(a, b)| [a, b]).collect();
    let mut out = Vec::with_capacity(edges.len());
    for (a, b) in edges {
        let line = Line::of(a, b);
        let (from, to) = (line.param(a), line.param(b));
        let (lo, hi) = (from.min(to), from.max(to));
        let mut cuts: Vec<Half> = verts
            .iter()
            .filter(|&&v| line.holds(v))
            .map(|&v| line.param(v))
            .filter(|&v| (lo..=hi).contains(&v))
            .collect();
        cuts.sort_unstable();
        cuts.dedup();
        if from < to {
            for w in cuts.windows(2) {
                out.push((line.point(w[0]), line.point(w[1])));
            }
        } else {
            for w in cuts.windows(2).rev() {
                out.push((line.point(w[1]), line.point(w[0])));
            }
        }
    }
    out
}

/// Which of the eight directions an edge runs in, numbered anticlockwise from east.
///
/// A mutation pass survives here, and it is worth saying why rather than leaving it unexplained.
/// Shifting one direction by an eighth of a turn shifts the preference list in [`stitch`] by one
/// place, which moves the about-turn from last to first and leaves the other seven in order. An
/// about-turn is unreachable: it would need two surviving edges on one line to run through the same
/// vertex in opposite directions, and [`boundary`] cancels by net direction, so a segment covered
/// both ways is not there at all. The remaining way to tell the mutant apart is a vertex that two
/// *different* conflated directions leave, which needs a pinch of four shapes and which nothing
/// here reaches. So it is equivalent on every input the engine can be given, and not a hole in the
/// tests - but it is only equivalent while that argument about [`boundary`] holds.
fn heading(a: Pt, b: Pt) -> usize {
    match ((b.0 - a.0).signum(), (b.1 - a.1).signum()) {
        (1, 0) => 0,
        (1, 1) => 1,
        (0, 1) => 2,
        (-1, 1) => 3,
        (-1, 0) => 4,
        (-1, -1) => 5,
        (0, -1) => 6,
        // The only case left is (1, -1); an edge of no length never reaches here.
        _ => 7,
    }
}

/// Walks the directed edges into closed rings.
///
/// At every vertex the sharpest left turn is taken first and the reversal last, which is what
/// makes an outer ring anticlockwise and a hole clockwise without either being identified as such.
/// Eight directions rather than four, which is the whole of the difference from the rectilinear
/// version: the preference runs from three eighths of a turn left to three eighths right, with the
/// about-turn after all of them.
fn stitch(edges: Vec<(Pt, Pt)>) -> Vec<Polygon> {
    let mut leaving: BTreeMap<Pt, Vec<usize>> = BTreeMap::new();
    for (i, (a, _)) in edges.iter().enumerate() {
        leaving.entry(*a).or_default().push(i);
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
            ring.push(Point::new(a.0, a.1));
            let h = heading(a, b);
            let options = leaving.get(&b).map_or(&[][..], Vec::as_slice);
            let mut next = None;
            for turn in [3, 2, 1, 0, 7, 6, 5, 4] {
                let want = (h + turn) % 8;
                next = options
                    .iter()
                    .copied()
                    .find(|&i| (!used[i] || i == start) && heading(edges[i].0, edges[i].1) == want);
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
        if ring.len() >= 3 {
            rings.push(Polygon {
                points: without_straight_points(ring),
            });
        }
    }
    rings
}

/// Drops every point the boundary runs straight through.
fn without_straight_points(ring: Vec<Point>) -> Vec<Point> {
    let n = ring.len();
    (0..n)
        .filter(|&i| {
            let (prev, here, next) = (ring[(i + n - 1) % n], ring[i], ring[(i + 1) % n]);
            let (ax, ay) = (here.x - prev.x, here.y - prev.y);
            let (bx, by) = (next.x - here.x, next.y - here.y);
            // A turn, which is a corner, is where the two steps are not parallel.
            ax * by - ay * bx != 0
        })
        .map(|i| ring[i])
        .collect()
}

/// The boundary of a set of trapezoids, as directed edges with the region on the left of each.
///
/// Every trapezoid contributes its four sides directed counter-clockwise, so a side two of them
/// share arrives twice in opposite directions and cancels. The one thing that needs care is a pair
/// of sides that overlap in *part* rather than in whole - a column boundary where the region is
/// taller on one side than the other - so every edge is first cut at every endpoint that lies on
/// the same line, after which an overlap is either whole or absent.
///
/// The counting is by net direction, so this is correct for any multiset of trapezoids rather than
/// only for a tiling: a segment covered twice the same way comes back twice.
fn boundary(traps: &[Trapezoid]) -> Vec<(Pt, Pt)> {
    let mut by_line: BTreeMap<Line, Vec<(Half, Half)>> = BTreeMap::new();
    for t in traps {
        let sides = [
            ((t.x0, t.lo0), (t.x1, t.lo1)),
            ((t.x1, t.lo1), (t.x1, t.hi1)),
            ((t.x1, t.hi1), (t.x0, t.hi0)),
            ((t.x0, t.hi0), (t.x0, t.lo0)),
        ];
        for (a, b) in sides {
            if a == b {
                // A degenerate side, which is how a triangle is held.
                continue;
            }
            let line = Line::of(a, b);
            by_line
                .entry(line)
                .or_default()
                .push((line.param(a), line.param(b)));
        }
    }

    let mut out = Vec::new();
    for (line, segs) in by_line {
        let cuts: BTreeSet<Half> = segs.iter().flat_map(|&(f, t)| [f, t]).collect();
        let mut net: BTreeMap<(Half, Half), i64> = BTreeMap::new();
        for &(f, t) in &segs {
            let (lo, hi, dir) = if f < t { (f, t, 1) } else { (t, f, -1) };
            let inner: Vec<Half> = cuts.range(lo..=hi).copied().collect();
            for w in inner.windows(2) {
                *net.entry((w[0], w[1])).or_default() += dir;
            }
        }
        for ((lo, hi), n) in net {
            let (from, to) = if n > 0 { (lo, hi) } else { (hi, lo) };
            for _ in 0..n.unsigned_abs() {
                out.push((line.point(from), line.point(to)));
            }
        }
    }
    out
}

/// `a op b` on octilinear operands, with each operand the union of its polygons.
///
/// Returns [`BooleanError::NotOctilinear`] for an edge at any angle other than a multiple of
/// forty-five degrees.
///
/// # Examples
///
/// ```
/// use rectilis_geom::{BoolOp, Point, Polygon, boolean_oct};
///
/// // A diamond with half-diagonals of ten: two hundred square units, and not a shape the
/// // rectilinear engine can take at all.
/// let diamond = Polygon {
///     points: vec![
///         Point::new(10, 0),
///         Point::new(0, 10),
///         Point::new(-10, 0),
///         Point::new(0, -10),
///     ],
/// };
///
/// let r = boolean_oct(&[diamond], &[], BoolOp::Or).unwrap();
/// assert_eq!(r.area_eighths(), 200 * 8);
/// ```
pub fn boolean_oct(a: &[Polygon], b: &[Polygon], op: BoolOp) -> Result<OctRegion, BooleanError> {
    let ea = edges_of(a, 0)?;
    let eb = edges_of(b, 1)?;
    Ok(sweep(&ea, &eb, op))
}

/// A line `y = m * x + c` in half units, with `m` one of `-1`, `0` and `1`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Lin {
    m: Half,
    c: Half,
}

impl Lin {
    fn at(self, x: Half) -> Half {
        self.m * x + self.c
    }

    /// The line through two points of a trapezoid's side.
    ///
    /// Exact: the side came from a line of slope -1, 0 or 1, so the rise is that slope times the
    /// run.
    ///
    /// Both of those are assumptions about the caller, and the two fail differently: a zero run
    /// divides by zero and panics, which is loud, while a rise that is not the run or zero makes
    /// the truncating division return some other line **silently**. Since
    /// [`OctRegion::rounded`] puts the result into a file, the quiet one is the one worth an
    /// assertion. Measured at zero violations over 35,076 trapezoids, swept, clipped and turned.
    fn through(x0: Half, y0: Half, x1: Half, y1: Half) -> Lin {
        debug_assert!(x1 > x0, "a side with no run: x {x0} to {x1}");
        debug_assert!(
            y1 == y0 || (y1 - y0).abs() == x1 - x0,
            "a side that is not octilinear: ({x0}, {y0}) to ({x1}, {y1})"
        );
        let m = (y1 - y0) / (x1 - x0);
        Lin { m, c: y0 - m * x0 }
    }

    /// Where the line reaches height `y`, or `None` when it never does or is always there.
    fn reaches(self, y: Half) -> Option<Half> {
        (self.m != 0).then(|| (y - self.c) / self.m)
    }

    /// Twice the height at the midpoint of `x0..x1`.
    ///
    /// The midpoint itself is a half of a half unit, so it is not representable; twice the height
    /// there is, and it orders the lines of a slab exactly. The ordering is well defined because
    /// every crossing is a slab boundary, so no two lines of a slab meet strictly inside it and
    /// equal values here mean one line rather than two.
    ///
    /// In 128 bits, and not as a precaution: `x0 + x1` is up to four times a coordinate and
    /// `2 * c` up to eight, so both leave the range of a `Half` well before
    /// [`MAX_OCT_COORD`] does. Nothing is ever stored at this width - the value is a sort key and
    /// a comparison, nothing more - so the cost is a wider register and the alternative was a
    /// bound eight times tighter.
    fn twice_at_mid(self, x0: Half, x1: Half) -> i128 {
        i128::from(self.m) * (i128::from(x0) + i128::from(x1)) + 2 * i128::from(self.c)
    }
}

/// A non-vertical edge of one polygon, spanning `x0 < x1`.
///
/// A vertical edge is dropped, as it is in the rectilinear engine: a vertical cut strictly inside a
/// slab never meets one, because its abscissa is a slab boundary.
struct Edge {
    x0: Half,
    x1: Half,
    line: Lin,
    /// Which polygon of the operand the edge belongs to.
    poly: u32,
}

fn edges_of(polys: &[Polygon], operand: usize) -> Result<Vec<Edge>, BooleanError> {
    let mut out = Vec::new();
    for (i, p) in polys.iter().enumerate() {
        let pts = &p.points;
        // Refused before anything is doubled, which is the only place it can be named. See
        // `MAX_OCT_COORD` for why the bound is where it is.
        if pts.iter().any(|q| {
            !(-MAX_OCT_COORD..=MAX_OCT_COORD).contains(&q.x)
                || !(-MAX_OCT_COORD..=MAX_OCT_COORD).contains(&q.y)
        }) {
            return Err(BooleanError::CoordinateOutOfRange {
                operand,
                polygon: i,
            });
        }
        for j in 0..pts.len() {
            let (s, e) = (pts[j], pts[(j + 1) % pts.len()]);
            let (dx, dy) = (e.x - s.x, e.y - s.y);
            if dx == 0 {
                // Vertical, or a repeated point. Neither contributes a crossing.
                continue;
            }
            let m = match dy {
                0 => 0,
                _ if dy == dx => 1,
                _ if dy == -dx => -1,
                _ => {
                    return Err(BooleanError::NotOctilinear {
                        operand,
                        polygon: i,
                    });
                }
            };
            out.push(Edge {
                x0: 2 * s.x.min(e.x),
                x1: 2 * s.x.max(e.x),
                line: line_through(s, m),
                poly: u32::try_from(i).unwrap_or(u32::MAX),
            });
        }
    }
    Ok(out)
}

/// The line of slope `m` through `p`, in half units.
///
/// In real units `y = m * x + (p.y - m * p.x)`. Doubling both coordinates gives
/// `Y = m * X + 2 * (p.y - m * p.x)`, so the intercept in half units is even, which is what makes
/// the crossing of two opposite diagonals land on an integer.
fn line_through(p: Point, m: Half) -> Lin {
    Lin {
        m,
        c: 2 * (p.y - m * p.x),
    }
}

/// The scanline: one pass over the slabs between consecutive abscissae.
fn sweep(a: &[Edge], b: &[Edge], op: BoolOp) -> OctRegion {
    let xs = abscissae(a, b);

    let mut traps = Vec::new();
    // The run of slabs whose result is `open`, still open at `rx0`. Merging a run is not a
    // tidying-up: a slab boundary the bounding lines run straight through is interior, and a
    // client that measures a boundary would count it. The lines are absolute, so equality across
    // the boundary means the two trapezoids are genuinely one and the merge loses nothing. Where a
    // crossing sits on the boundary the lines swap order, the spans differ, and the run ends.
    let mut run: Option<(Half, Vec<Span>)> = None;
    for w in xs.windows(2) {
        let (x0, x1) = (w[0], w[1]);
        let sa = spans_at(a, x0, x1);
        let sb = spans_at(b, x0, x1);
        let spans = combine(&sa, &sb, op, x0, x1);
        match &mut run {
            Some((_, open)) if *open == spans => {}
            Some((rx0, open)) => {
                flush(&mut traps, *rx0, x0, open);
                *rx0 = x0;
                *open = spans;
            }
            None => run = Some((x0, spans)),
        }
    }
    // The last slab ends at the last abscissa, which no window opens, so the run closes here.
    if let (Some((rx0, open)), Some(&end)) = (run, xs.last()) {
        flush(&mut traps, rx0, end, &open);
    }
    OctRegion { traps }
}

/// Emits one trapezoid per span of a closed run of slabs.
///
/// No emptiness check, because an empty trapezoid cannot arrive here and a guard that cannot fire
/// is worse than the argument it stands in for. A trapezoid's area is
/// `(x1 - x0) * ((hi0 - lo0) + (hi1 - lo1))`; the run has width, so an area of zero would need the
/// two bounding lines to meet at both sides, which makes them one line, and `combine` emits a pair
/// of *consecutive distinct* boundaries. A mutant that dropped the guard survived the whole file,
/// which is how this was found; the corpus test asserts the property instead, where it can fail.
fn flush(out: &mut Vec<Trapezoid>, x0: Half, x1: Half, spans: &[Span]) {
    for &(lo, hi) in spans {
        out.push(Trapezoid {
            x0,
            x1,
            lo0: lo.at(x0),
            hi0: hi.at(x0),
            lo1: lo.at(x1),
            hi1: hi.at(x1),
        });
    }
}

/// Every abscissa at which the covered intervals of either operand can change: the endpoints of
/// every edge, and every crossing of two edges of different slope.
///
/// The crossings are what the rectilinear engine has no need of, and they are taken over both
/// operands together rather than within each: where the top edge of one operand rises and the top
/// edge of the other falls, the shape of their intersection changes at the crossing even though
/// neither operand changes there.
fn abscissae(a: &[Edge], b: &[Edge]) -> Vec<Half> {
    let mut xs: Vec<Half> = a.iter().chain(b).flat_map(|e| [e.x0, e.x1]).collect();

    let all: Vec<&Edge> = a.iter().chain(b).collect();
    for (i, e) in all.iter().enumerate() {
        for f in &all[i + 1..] {
            if let Some(x) = crossing(e, f) {
                xs.push(x);
            }
        }
    }

    xs.sort_unstable();
    xs.dedup();
    xs
}

/// Where two edges cross, if they cross strictly inside the `x` range both span.
///
/// A crossing at a shared endpoint is already an abscissa and is not wanted twice. Relaxing either
/// inequality below is an equivalent mutation rather than a defect, and a mutation pass says so:
/// the bounds are themselves edge endpoints, so they are already in the list and `dedup` drops the
/// repeat. Strict is kept because it says what is meant.
fn crossing(e: &Edge, f: &Edge) -> Option<Half> {
    let den = e.line.m - f.line.m;
    if den == 0 {
        return None;
    }
    let (lo, hi) = (e.x0.max(f.x0), e.x1.min(f.x1));
    if lo >= hi {
        return None;
    }
    // In 128 bits for the same reason as `twice_at_mid`: a difference of two intercepts is up to
    // eight times a coordinate. The quotient is an abscissa between `lo` and `hi`, so it fits a
    // `Half` whenever it is wanted at all, and the conversion says so rather than assuming it.
    let num = i128::from(f.line.c) - i128::from(e.line.c);
    // Exact by construction - the intercepts are even and the denominator is 1 or 2 in magnitude -
    // but the division is the one place the engine could lose a coordinate, so it is checked
    // rather than assumed.
    if num % i128::from(den) != 0 {
        return None;
    }
    let x = Half::try_from(num / i128::from(den)).ok()?;
    (lo < x && x < hi).then_some(x)
}

/// A covered interval of a slab, as its lower and upper bounding lines.
type Span = (Lin, Lin);

/// The covered intervals of one operand in the slab `x0..x1`: the union over polygons of the
/// even-odd pairs of their crossing heights.
///
/// Only an edge spanning the whole slab is active, which is every edge that meets its interior,
/// because every endpoint is a slab boundary.
fn spans_at(edges: &[Edge], x0: Half, x1: Half) -> Vec<Span> {
    let mut per_poly: Vec<(u32, i128, Lin)> = edges
        .iter()
        .filter(|e| e.x0 <= x0 && e.x1 >= x1)
        .map(|e| (e.poly, e.line.twice_at_mid(x0, x1), e.line))
        .collect();
    per_poly.sort_unstable_by_key(|&(poly, v, _)| (poly, v));

    let mut spans = Vec::new();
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
                spans.push((pair[0].2, pair[1].2));
            }
        }
    }
    // The spans of different polygons may overlap; `combine` rebuilds its result from every
    // boundary and tests membership with `covers`, so it does not need them disjoint.
    spans
}

/// `a op b` on the spans of one slab, by a sweep up the scan line.
fn combine(a: &[Span], b: &[Span], op: BoolOp, x0: Half, x1: Half) -> Vec<Span> {
    // Every boundary at which membership of either operand can change, ordered by height at the
    // slab's midpoint. Two boundaries with the same height there are the same line, because a
    // crossing strictly inside a slab is impossible by construction.
    let mut ys: Vec<(i128, Lin)> = a
        .iter()
        .chain(b)
        .flat_map(|&(lo, hi)| [lo, hi])
        .map(|l| (l.twice_at_mid(x0, x1), l))
        .collect();
    ys.sort_unstable_by_key(|&(v, _)| v);
    ys.dedup_by_key(|&mut (v, _)| v);

    let mut out: Vec<Span> = Vec::new();
    for w in ys.windows(2) {
        let (lo, hi) = (w[0], w[1]);
        if !op.holds(covers(a, lo.0, x0, x1), covers(b, lo.0, x0, x1)) {
            continue;
        }
        match out.last_mut() {
            Some(last) if last.1 == lo.1 => last.1 = hi.1,
            _ => out.push((lo.1, hi.1)),
        }
    }
    out
}

/// True if a span list covers the sliver immediately above the boundary at height `v`, which is
/// twice a height at a slab's midpoint as [`Lin::twice_at_mid`] gives it.
fn covers(spans: &[Span], v: i128, x0: Half, x1: Half) -> bool {
    spans
        .iter()
        .any(|&(lo, hi)| lo.twice_at_mid(x0, x1) <= v && v < hi.twice_at_mid(x0, x1))
}
