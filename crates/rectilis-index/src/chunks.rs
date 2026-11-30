// SPDX-License-Identifier: MIT OR Apache-2.0
//! Streaming a flat shape query, one square of its region at a time.
//!
//! [`Index::query`](crate::Index::query) drives the walk itself and pushes results at a sink,
//! while a caller that wants to read a large answer a piece at a time has to pull. This is the
//! bridge: cut the region into squares, run the ordinary query over one square, hand that square's
//! shapes out, advance. Memory is bounded by a square rather than by the file, and nothing has to
//! be cancelled when a caller stops reading - it simply stops asking.
//!
//! The difficulty is not the loop. Cutting a region does **not** cut the polygons in it: a flat
//! query answers with whole polygons, so a polygon straddling a cut meets two squares and a plain
//! loop would send it twice. See [`ShapeChunks::next_chunk`] for the rule that decides which
//! square owns it, and [`ChunkError::Rounded`] for the one case where that rule cannot be used and
//! the question is refused instead.
use std::fmt;

use rectilis_geom::{Point, Rect};

use crate::model::{CellId, Control, LayerKey};
use crate::qcache::QueryCache;
use crate::query::{
    LayerFilter, Query, QueryContext, QueryEvent, QueryOptions, ResultForm, ShapeBatch,
};
use crate::{Index, IndexError};

/// Why a square could not be answered.
#[derive(Debug)]
pub enum ChunkError {
    /// The index itself refused.
    Index(IndexError),
    /// A cell under this one is placed so that the engine cannot put its geometry on the database
    /// grid exactly, so it rounds and says so.
    ///
    /// Three placements do that, and an earlier wording here named only the first: a turn that is
    /// not a quarter of a circle, a magnification that is not a whole number, and a displacement
    /// that is not whole. `Exact::of` in `query.rs` is the authority.
    ///
    /// A chunked walk cannot be trusted there, and the reason is worth stating because the engine
    /// is not at fault. Which square delivers a polygon is decided here from the polygon and the
    /// caller's region, and that rests on the engine keeping a polygon whenever its **bounding
    /// box** meets the region. Under a turned placement the engine culls more closely than that -
    /// it works on the geometry in the cell's own coordinates - so the square this walk would make
    /// the owner of a turned polygon may be a square that never receives it, while its neighbours
    /// do. The polygon would then be dropped from the answer without any error, which is the one
    /// outcome that must not be shipped. The union over the squares is complete; it is the
    /// ownership that cannot be decided in advance.
    ///
    /// [`Index::query`] over the caller's whole region has no such difficulty, so the answer is to
    /// ask it: one query, one answer, and the memory bounded by the region as it has always been.
    Rounded,
}

impl ChunkError {
    /// The machine code of this failure.
    pub fn code(&self) -> crate::error::ErrorCode {
        match self {
            ChunkError::Index(e) => e.code(),
            ChunkError::Rounded => crate::error::ErrorCode::RoundedPlacement,
        }
    }

    /// The limit this failure hit, when it is one.
    pub fn limit(&self) -> Option<crate::error::Limit> {
        match self {
            ChunkError::Index(e) => e.limit(),
            ChunkError::Rounded => None,
        }
    }
}

impl fmt::Display for ChunkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ChunkError::Index(e) => write!(f, "{e}"),
            ChunkError::Rounded => write!(
                f,
                "a cell under this one is placed so the engine cannot put its geometry on the \
                 database grid exactly - a turn that is not a quarter of a circle, a magnification \
                 that is not whole, or a displacement that is not whole - so it rounds, and a walk \
                 in squares could drop a polygon silently; ask for the whole region in one query \
                 instead"
            ),
        }
    }
}

impl std::error::Error for ChunkError {}

impl From<IndexError> for ChunkError {
    fn from(e: IndexError) -> Self {
        ChunkError::Index(e)
    }
}

/// One polygon of an answer: the layer it is on, and its points in output coordinates.
pub type Shape = (LayerKey, Vec<Point>);

/// A pull over the shapes of a flat query, a square of the region at a time.
///
/// The index is passed to each [`next_chunk`](Self::next_chunk) rather than held, so that a
/// binding in another language can own the cursor without owning a borrow of the index.
pub struct ShapeChunks {
    cell: CellId,
    region: Rect,
    side: u64,
    across: u64,
    down: u64,
    ix: u64,
    iy: u64,
    done: bool,
    hits: u64,
    /// Decoded cells kept between the squares, so the hierarchy is descended once rather than once
    /// per square. Small on purpose: a megabyte buys the whole improvement in the table above and
    /// two hundred and fifty-six buy nothing more, because what it holds is the decoded cells and
    /// not the geometry. A cursor whose job is to bound memory must not take much of it to do so.
    ///
    /// The engine says a cache does not change an answer, and that claim is held here rather than
    /// taken: every equality test of this walk compares it with the listing query, which has no
    /// cache, so a cache that changed anything would fail them.
    cache: QueryCache,
    /// Set by [`with_budget`](Self::with_budget): the most points one step may hand over. The
    /// side is then not chosen in advance at all, and `pending` is the work list of squares still
    /// to walk, which replaces the grid.
    budget: Option<u64>,
    pending: Vec<Rect>,
    steps: u64,
}

/// How a step decides which of the polygons it sees it keeps.
///
/// Two grids, one rule. The grid walk divides a canonical point by the side; the budgeted walk
/// tests it against the square, because its squares are not all the same size and there is no side
/// to divide by. Both partition the region, which is the whole of what the rule needs.
enum Owner {
    /// Square `(ix, iy)` of the uniform grid.
    Grid(u64, u64),
    /// This square of a partition cut to no fixed size. The squares are disjoint as **inclusive**
    /// boxes - a cut puts `mid` in one and `mid + 1` in the next - so no half-open convention is
    /// needed and no far edge is a special case.
    Square(Rect),
}

impl ShapeChunks {
    /// A cursor over `region` of `cell`, in squares `chunk` units across.
    ///
    /// `chunk` of 0 cuts the longer side into [`SQUARES_PER_AXIS`] parts, which is a rule of this
    /// walk's own. It first borrowed the one [`crate::diff`] uses, on the argument that both want a
    /// step whose cost is bounded by the step rather than by the file - and a measurement
    /// disproved it. A comparison's step does work in proportion to its own region; a shape
    /// query's step pays a fixed descent of the hierarchy whatever it finds there, so squares with
    /// little in them are almost all overhead. Measured over a sixty-fourth of a die holding ten
    /// thousand shapes, against one query of the same region:
    ///
    /// | squares | as it is now | with the shared cache removed |
    /// |---------|--------------|-------------------------------|
    /// | 16      | **1.6x**     | 2.4x                          |
    /// | 64      | 2.4x         | 5.3x                          |
    /// | 256     | 5.4x         | 16.8x                         |
    /// | 4096    | 53.5x        | 244x                          |
    ///
    /// Diff's rule gives 4096 squares whatever the region, so the default it was borrowed for cost
    /// two orders of magnitude. A borrowed justification is not a justification.
    ///
    /// Sixteen squares is a trade and not a free choice, but the trade is **not** the one an
    /// earlier wording here claimed. It said the memory bound is a sixteenth of the answer. A
    /// sixteenth is of the region's *area*; what is held is whatever the densest square holds, and
    /// the side is chosen without ever asking what is in the region. Two windows of the same size,
    /// one holding 40,400 shapes in a patch a quarter of the window across and one holding 400
    /// scattered, with the peak shapes delivered by a single square:
    ///
    /// | squares | dense peak | sparse peak | dense cost | sparse cost |
    /// |---------|------------|-------------|------------|-------------|
    /// | 1       | 40,400     | 400         | 1.0x       | 1.0x        |
    /// | 16      | **40,000** | **400**     | 1.0x       | 1.8x        |
    /// | 256     | 2,500      | 400         | 1.5x       | 7.8x        |
    /// | 1024    | 625        | 400         | 2.9x       | 25x         |
    ///
    /// So the default takes one per cent off the dense peak and nothing at all off the sparse one,
    /// while costing the sparse region 1.8 times one query for that nothing. The peaks are exact
    /// counts and repeat; the costs are three runs agreeing to within a few per cent.
    ///
    /// The fair other half, measured on the evenly placed fixture the tests use rather than
    /// assumed: where the content *is* spread across the region, sixteen squares hold 169 of 2,304
    /// shapes against the 144 a sixteenth would be - so the old phrase was right for an even
    /// layout and wrong as a promise. The error was calling it the bound.
    ///
    /// What this walk promises, then, is that it holds one square of the answer and not the file -
    /// which is worth having, since a square can be made as small as the caller likes. What it
    /// does **not** promise is a bound that is any particular fraction of the answer, and a bound
    /// that is a fraction of the answer would not be a bound anyway: it would be a ratio, growing
    /// with the file. A caller who needs an absolute bound passes `chunk` small enough for the
    /// densest part of the region and pays what the table says. Choosing that side from the
    /// region's content rather than its size is on the roadmap and not done.
    pub fn new(cell: CellId, region: Rect, chunk: u64) -> Self {
        let side = if chunk == 0 {
            region
                .width()
                .max(region.height())
                .div_ceil(SQUARES_PER_AXIS)
                .max(1)
        } else {
            chunk
        };
        // An empty or inverted box is not a region, and the arithmetic below would clamp a low
        // bound above a high one. The same judgement `clipped` makes in the geometry crate, and
        // the same one that stopped an inverted rectangle reporting an area of 1.8e20: nothing is
        // asked rather than something being made up. A caller reaching this with `Rect`'s fields
        // set by hand gets an empty answer, which the documentation says.
        let empty = region.min.x > region.max.x || region.min.y > region.max.y;
        Self {
            cell,
            region,
            side,
            across: if empty {
                0
            } else {
                steps(region.width(), side)
            },
            down: if empty {
                0
            } else {
                steps(region.height(), side)
            },
            ix: 0,
            iy: 0,
            done: empty,
            hits: 0,
            cache: QueryCache::new(CACHE_BYTES),
            budget: None,
            pending: Vec::new(),
            steps: 0,
        }
    }

    /// A cursor that holds at most `budget` **points** at a time, cutting the region as finely as
    /// that needs and no finer. A point is 16 bytes of what this hands over, plus about 32 bytes
    /// a polygon for its vector, so the budget is close to a bound in bytes.
    ///
    /// Points and not polygons, which is a correction and not a preference. A budget in polygons
    /// was honoured exactly - no step over the count asked for - while a step held **470 times**
    /// what a caller sizing for rectangles would expect: ten thousand 2,000-point polygons, a
    /// budget of 100, and a step carrying 182,000 points, 2.8 MiB where 6 KiB was asked for. The
    /// public corpus cannot show this, a polygon in it being 4.0 to 4.1 points over 1.2 million of
    /// them, but the format allows thousands and merged boolean output, an OPC'd mask layer and
    /// analog geometry all reach that order. A budget in points also subsumes one in polygons up
    /// to a constant, a polygon holding at least three points, where the reverse does not hold at
    /// all.
    ///
    /// [`new`](Self::new) chooses the side from the region's **size**, which cannot see what is in
    /// it. The table above shows what that costs at both ends: on a window whose shapes sit in a
    /// quarter of it, sixteen squares take one per cent off the peak; on a nearly empty window they
    /// take nothing off it and still charge 1.8 times one query, and cutting that window into 1,024
    /// squares leaves the peak where it was and charges twenty-five times.
    ///
    /// So this form estimates nothing. It walks a square, and if the square would hand over more
    /// points than the budget it **stops the walk**, throws away what it had, and walks the two halves of
    /// that square instead. Discarding is the point: a cursor that walked the whole oversized square to
    /// find out it was oversized would have held the oversized amount, which is the thing being
    /// bounded.
    ///
    /// Stopping is cheap, measured before this was built rather than assumed, since the engine's
    /// fixed descent is what the 244x lesson above was about. Over a three-level hierarchy of a
    /// million polygons, walked whole in 73 ms:
    ///
    /// | stopped at | cost          |
    /// |------------|---------------|
    /// | 1          | 0.1% of whole |
    /// | 10,000     | 1.1%          |
    /// | 100,000    | 10%           |
    ///
    /// A stopped walk costs what it delivered and not what it would have delivered, the descent
    /// itself being about a thousandth of the walk it abandons.
    ///
    /// What the re-walking costs is the question that matters, and the comparison has to be
    /// against what a caller can actually do. A caller who must **guarantee** a peak and does not
    /// know the layout has to size a fixed side for the worst case. Two layouts holding the same
    /// million polygons over the same window - one spread evenly, one crowded into a tenth of it -
    /// against one query of the whole window:
    ///
    /// | asked for         | even: peak, cost | crowded: peak, cost |
    /// |-------------------|------------------|---------------------|
    /// | side 500          | 100, 3.3x        | 1,600, 2.4x         |
    /// | side 250          | 25, 9.4x         | 400, 5.8x           |
    /// | **budget 1,000**  | **992, 1.9x**    | **992, 6.0x**       |
    ///
    /// The same side gives peaks sixty-four times apart on the two layouts, so the only fixed side
    /// that holds a bound of a thousand on both is 250, at 9.4x and 5.8x. The budget holds it at
    /// 1.9x and 6.0x - five times cheaper where the fixed side over-cuts, and four per cent dearer
    /// where the fixed side happens to be the right size. **The side returns a number nobody
    /// chose; the budget returns the one that was asked for.** Three runs, agreeing within a few
    /// per cent.
    ///
    /// Where it is not a trade at all: a region holding less than the budget is walked **once**,
    /// whatever its size. The fixed side cuts it sixteen ways and charges 1.8 times one query for
    /// a peak it did not lower, which is the measurement at the top of this table.
    ///
    /// Two things a caller should know, because neither is free. **A step may hand over nothing
    /// and not be the end**: a square that was too full gives an empty answer and is replaced by
    /// its two halves, which is the same shape as a square that held nothing, on purpose - one call
    /// stays one walk, so the work between two calls stays bounded and an interrupt is still seen.
    /// And **a budget smaller than what one indivisible thing holds cannot be met**: shapes with
    /// the same bounding box are separated by no cut, and neither is a single polygon of more
    /// points than the budget, so such a square is walked to the end and the answer is whole
    /// rather than short. The budget gives way, never the answer. A budget of 0 is read as 1.
    pub fn with_budget(cell: CellId, region: Rect, budget: u64) -> Self {
        let empty = region.min.x > region.max.x || region.min.y > region.max.y;
        Self {
            cell,
            region,
            side: 0,
            across: 0,
            down: 0,
            ix: 0,
            iy: 0,
            done: empty,
            hits: 0,
            cache: QueryCache::new(CACHE_BYTES),
            budget: Some(budget.max(1)),
            pending: if empty { Vec::new() } else { vec![region] },
            steps: 0,
        }
    }

    /// The side the cursor is stepping in, which `chunk` of 0 left to the engine.
    ///
    /// 0 for a cursor from [`with_budget`](Self::with_budget), which has no one side: it cuts a
    /// square only where the budget asks, so the squares of one walk differ in size.
    pub fn side(&self) -> u64 {
        self.side
    }

    /// How often a square found a decoded cell the cursor's shared cache already held.
    ///
    /// The reason this is public is that it is the only way a test can tell whether the cache is
    /// doing anything: a fixture of one flat cell has no hierarchy to descend, so an equality test
    /// over it would hold the cache to nothing while appearing to cover it.
    pub fn cache_hits(&self) -> u64 {
        self.hits
    }

    /// Squares walked so far, a square that was too full and got cut up counting as one.
    ///
    /// A caller may report progress with it. It is public for the reason
    /// [`cache_hits`](Self::cache_hits) is: a budget changes how finely the region is cut and
    /// **nothing else a caller can see**, since the answer is the same either way - so without
    /// this, a binding that dropped the budget on the way through would pass every test it had.
    pub fn steps(&self) -> u64 {
        self.steps
    }

    /// The shapes of the next square, which may be none, or `None` once the region is exhausted.
    ///
    /// One call is one square, and an empty answer means that square held nothing rather than that
    /// the region is finished. Skipping the empty squares is left to the caller on purpose: a
    /// region cut small enough has more squares than any loop should run through unattended, and a
    /// caller that owns the loop can stop, report progress or respond to an interrupt, which a
    /// cursor that swallowed the empties inside one call could not.
    ///
    /// Each polygon is sent by the one square that owns it, and the owner is the square holding
    /// the polygon's **canonical point**: the lower-left corner of its bounding box clamped into
    /// the queried region. Three things make that exact, and all three are needed.
    ///
    /// - It is computed from the polygon and the caller's whole region, never from the square, so
    ///   every square that sees the polygon agrees on the owner and exactly one square keeps it.
    /// - A flat query keeps a polygon when its bounding box meets the region, so that box and the
    ///   region always overlap and the clamped corner is a point of both. No polygon is left
    ///   without an owner. **This is where the rule has a limit**, and it is the limit
    ///   [`ChunkError::Rounded`] refuses: under a placement turned off the axes the engine culls
    ///   on the geometry in the cell's own coordinates, which is closer than the box, so the owner
    ///   may be a square that never receives the polygon.
    ///
    ///   The refusal is **wider than that**, and a measurement says so rather than an argument: it
    ///   fires on anything the engine reports as rounded, which includes a quarter turn with a
    ///   magnification that is not whole - and that case loses nothing, because an axis-aligned
    ///   magnification carries an axis-aligned box onto an axis-aligned box and the premise holds.
    ///   120 window-and-side pairs over such a fixture lost and doubled nothing. Narrowing it needs
    ///   the engine to say *which* of the three reasons it rounded for, which `Rounded` does not
    ///   carry, so the refusal is deliberately the safe side of a line the cursor cannot see.
    /// - The owner index must land **in** the grid, since no other square is visited. The
    ///   quotient is therefore clamped to the last square, and that clamp carries weight: a
    ///   bounding box beginning exactly on the far edge of the region divides to one index past
    ///   the grid when the side divides the region evenly, and without the clamp its polygon is
    ///   never sent at all. A test holds that corner.
    ///
    /// The owner is found by dividing rather than by testing bounds, so a point on a cut belongs
    /// to one square by arithmetic and needs no half-open convention.
    ///
    /// Clamping the corner *up* into the region carries weight too, and an earlier note here said
    /// it did not. Removing it on its own is **caught**: the subtraction then underflows, the
    /// saturating conversion reads the owner as the *last* square, and a polygon beginning before
    /// the region is lost because that square need not touch it. Only removing the clamp and the
    /// saturation together - so that such an owner falls to the *first* square, which every grid
    /// visits - keeps the answer, and that pair is equivalent rather than correct for the reason
    /// the clamp gives. A review found the earlier note's mutant changed two things at once, which
    /// is how an equivalence can look established when it is not.
    pub fn next_chunk(&mut self, index: &Index) -> Option<Result<Vec<Shape>, ChunkError>> {
        if self.done {
            return None;
        }
        if self.budget.is_some() {
            return self.next_budgeted(index);
        }
        let (ix, iy) = (self.ix, self.iy);
        self.ix += 1;
        if self.ix == self.across {
            self.ix = 0;
            self.iy += 1;
            // Counted as a pair and never as one index into `across * down`, because that product
            // is past `u64` for a region of the whole coordinate space cut into small squares.
            self.done = self.iy == self.down;
        }
        let square = self.square(ix, iy);
        self.steps += 1;
        let walked = self.walk(index, square, None, &Owner::Grid(ix, iy));
        self.hits += walked.hits;
        match walked.end {
            End::Refused(e) => {
                self.done = true;
                Some(Err(e))
            }
            // A cap was not asked for, so it cannot have been reached.
            End::Capped | End::Finished => Some(Ok(walked.kept)),
        }
    }

    /// One step of a cursor that was given a budget instead of a side: walk the next square on the
    /// work list, and if it would hand over too much, replace it with its two halves.
    fn next_budgeted(&mut self, index: &Index) -> Option<Result<Vec<Shape>, ChunkError>> {
        let budget = self.budget?;
        let Some(square) = self.pending.pop() else {
            self.done = true;
            return None;
        };
        // Decided before the walk, not after it: a square no cut can divide is walked to the end,
        // because the alternative is a short answer and the budget is the thing that gives way.
        let parts = halves(square);
        self.steps += 1;
        let cap = (!parts.is_empty()).then_some(budget);
        let walked = self.walk(index, square, cap, &Owner::Square(square));
        self.hits += walked.hits;
        match walked.end {
            End::Refused(e) => {
                self.done = true;
                Some(Err(e))
            }
            End::Capped => {
                // Thrown away, which is the whole point. Keeping it would mean the cursor had held
                // the oversized square in order to learn it was oversized.
                drop(walked.kept);
                self.pending.extend(parts);
                Some(Ok(Vec::new()))
            }
            End::Finished => Some(Ok(walked.kept)),
        }
    }

    /// Walk `square`, keeping the polygons `owner` claims, and stop once `cap` of them are held.
    ///
    /// A capped walk **cannot report rounding**, because the engine sends that at the end of a
    /// walk and this one did not reach the end - the same shape as the defect once found in the C
    /// surface's `exact`. It is sound here only because a capped square is discarded and replaced
    /// by its halves, and halving ends at a square no cut divides, which is walked with no
    /// cap. So every polygon of the answer is delivered by a walk that ran to the end, and any
    /// rounded cell is seen by one of them.
    fn walk(&self, index: &Index, square: Rect, cap: Option<u64>, owner: &Owner) -> Walked {
        let query = Query {
            region: Some(square),
            layers: LayerFilter::All,
            form: ResultForm::Flat,
            texts: false,
            ..Query::flat(self.cell)
        };
        let mut kept: Vec<Shape> = Vec::new();
        let mut held = 0u64;
        let mut failed = None;
        let mut rounded = false;
        let mut capped = false;
        let ctx = QueryContext {
            cache: Some(&self.cache),
            cancel: None,
            hidden: None,
            context: None,
        };
        let result = index.query_with(&query, &QueryOptions::default(), ctx, &mut |event| {
            // The engine's own word that this answer is not exact, which is exactly the
            // condition under which ownership cannot be decided here. Taken as a refusal and
            // not as a warning, because the loss it stands for is silent.
            if matches!(event, QueryEvent::Rounded(_)) {
                rounded = true;
                return Control::Stop;
            }
            if let QueryEvent::Shapes(ShapeBatch {
                key,
                starts,
                points,
            }) = event
            {
                for w in starts.windows(2) {
                    let ring = &points[w[0] as usize..w[1] as usize];
                    match Rect::bounding(ring.iter().copied()) {
                        Some(bb) if self.owned_by(owner, bb) => {
                            // Points and not polygons, because points are what the caller holds:
                            // a budget in polygons was honoured exactly while a step held 470
                            // times what a caller sizing for rectangles would expect, the format
                            // allowing a polygon of thousands of points.
                            //
                            // Asked before the polygon is taken, not after. Counting afterwards
                            // lets one polygon carry the total past the budget, and the budget
                            // bounds what is **held** - including by a walk about to be thrown
                            // away - so it has to be asked whether the polygon would fit. It also
                            // means a square holding exactly the budget is handed over rather
                            // than halved for being one point too full. Nothing is dropped: the
                            // walk stops and the square is halved instead, except that a polygon
                            // no cut can divide is taken even when it alone is over the budget,
                            // which is the floor. The engine's own batch is held too while it is
                            // being read, which is why the budget bounds this cursor's answer and
                            // not every byte the walk touches.
                            if !kept.is_empty() && cap.is_some_and(|c| held + ring.len() as u64 > c)
                            {
                                capped = true;
                                return Control::Stop;
                            }
                            held += ring.len() as u64;
                            kept.push((key, ring.to_vec()));
                        }
                        Some(_) => {}
                        // A polygon with no points has no canonical point and so no owner.
                        // The listing query does not send one either, since it bounds every
                        // polygon it keeps; this arm is here because `bounding` is fallible
                        // and silently dropping is the wrong way to say "cannot happen".
                        None => failed = Some(()),
                    }
                }
            }
            Control::Continue
        });
        // Any refusal ends the walk, and that is deliberate rather than tidy. The square was
        // stepped over before the query ran, so a cursor that stayed alive would hand a
        // caller who caught the error the *next* square and no sign that one was missed -
        // a short answer wearing the shape of a complete one. A review raised it as the one
        // thing it could not probe, there being no way to make the index refuse on demand.
        debug_assert!(failed.is_none(), "a polygon with no points");
        let hits = result.as_ref().map_or(0, |s| s.shared_cache_hits);
        let end = match result {
            Err(e) => End::Refused(e.into()),
            Ok(_) if rounded => End::Refused(ChunkError::Rounded),
            Ok(_) if capped => End::Capped,
            Ok(_) => End::Finished,
        };
        Walked { kept, hits, end }
    }

    /// Square `(ix, iy)` of the grid, cut to the region at the far edges.
    fn square(&self, ix: u64, iy: u64) -> Rect {
        let at = |origin: i64, i: u64, limit: i64| {
            let lo = i128::from(origin) + i128::from(i) * i128::from(self.side);
            let hi = lo + i128::from(self.side);
            (
                lo.clamp(i128::from(origin), i128::from(limit)) as i64,
                hi.clamp(i128::from(origin), i128::from(limit)) as i64,
            )
        };
        let (x0, x1) = at(self.region.min.x, ix, self.region.max.x);
        let (y0, y1) = at(self.region.min.y, iy, self.region.max.y);
        Rect {
            min: Point::new(x0, y0),
            max: Point::new(x1, y1),
        }
    }

    /// Whether this step owns a polygon whose bounding box is `bb`.
    fn owned_by(&self, owner: &Owner, bb: Rect) -> bool {
        match owner {
            Owner::Grid(ix, iy) => self.owns(*ix, *iy, bb),
            // The canonical point is the same one the grid rule uses - the box's lower-left corner
            // clamped into the caller's whole region - and the squares of the partition are
            // disjoint inclusive boxes, so it lies in exactly one of them.
            Owner::Square(square) => square.contains(Point::new(
                bb.min.x.clamp(self.region.min.x, self.region.max.x),
                bb.min.y.clamp(self.region.min.y, self.region.max.y),
            )),
        }
    }

    /// Whether square `(ix, iy)` owns a polygon whose bounding box is `bb`.
    fn owns(&self, ix: u64, iy: u64, bb: Rect) -> bool {
        let index = |lo: i64, origin: i64, count: u64| {
            let from =
                u64::try_from(i128::from(lo.max(origin)) - i128::from(origin)).unwrap_or(u64::MAX);
            (from / self.side).min(count - 1)
        };
        index(bb.min.x, self.region.min.x, self.across) == ix
            && index(bb.min.y, self.region.min.y, self.down) == iy
    }
}

/// What one walk of a square gave back.
struct Walked {
    kept: Vec<Shape>,
    hits: u64,
    end: End,
}

/// How a walk ended, which is three things and not two.
enum End {
    /// Ran to the end of the square.
    Finished,
    /// Stopped because the cap was reached, so what it kept is a prefix and must be discarded.
    Capped,
    Refused(ChunkError),
}

/// `r` with its longer side cut in two, or nothing when neither side can be cut.
///
/// The halves meet at `mid` and `mid + 1` rather than both holding `mid`, so the parts are
/// disjoint as inclusive boxes and the cut side is strictly smaller than `r`'s - which is what
/// makes the subdivision terminate. A box one unit across in both axes yields no parts at all,
/// and that is the floor a budget cannot be held below.
///
/// **Two parts and not four**, which was measured rather than assumed. A coarser cut turns one
/// square that is barely over the budget into four or sixteen that are far under it, and each of
/// those is a separate walk paying its own descent - so a coarse cut re-creates, inside the
/// budget, the over-cutting the budget exists to replace. Measured on 250,000 polygons over three
/// layouts (uniform, crowded into a hundredth of the window, and dense rows with empty channels)
/// at three budgets: the steps that carry the answer are 1.09-1.35x the fewest possible when the
/// longer side is halved, 1.22-2.69x in quarters and 1.98-2.94x in sixteenths, and the worst time
/// of the three layouts is lowest for halving at every budget. The same comparison on a fixture
/// small enough for a test is noisier, a handful of leaves quantising badly either way, and gives
/// 1.6-1.9x for halving against 1.7-3.0x for quarters; that one is held by
/// `a_budget_is_used_and_not_merely_respected`, with a ceiling above what was measured.
/// The roadmap entry holds the table, the cost - up to 45% on a uniform layout at a loose budget,
/// and up to 2.7 times the polygons walked and discarded - and the counter-argument.
fn halves(r: Rect) -> Vec<Rect> {
    // In `i128` because `hi - lo` is past `i64` for a box spanning the coordinate space.
    let cut = |lo: i64, hi: i64| -> Option<i64> {
        (hi > lo).then(|| (i128::from(lo) + (i128::from(hi) - i128::from(lo)) / 2) as i64)
    };
    // The longer side, which is a correctness rule and not a preference: cutting the shorter one
    // runs that axis out while the other is still a million units long, and a square that can no
    // longer be cut is walked to the end - so the budget would give way on a region that could
    // still have been divided. `a_long_region_holds_its_budget_by_cutting_its_length` holds this.
    // There is also no second axis to fall back to, since a side too short to cut leaves the
    // other no longer; a mutation removing that fallback was caught by nothing, which is how the
    // branch was found to be unreachable.
    let wide = r.width() >= r.height();
    let (lo, hi) = if wide {
        (r.min.x, r.max.x)
    } else {
        (r.min.y, r.max.y)
    };
    let Some(mid) = cut(lo, hi) else {
        return Vec::new();
    };
    let mut left = r;
    let mut right = r;
    if wide {
        left.max.x = mid;
        right.min.x = mid + 1;
    } else {
        left.max.y = mid;
        right.min.y = mid + 1;
    }
    vec![left, right]
}

/// Parts the longer side of a region is cut into when the caller leaves the side to the engine.
/// Sixteen squares: see the table on [`ShapeChunks::new`] for why it is not more.
///
/// **No test holds this number**, and none can hold it well: the square count does not change the
/// answer, so every equality test passes whatever it is, and a test that asserted a time would
/// fail on a loaded machine rather than on a mistake. What holds it is the measurement written
/// into the table, and a reader who changes it should take the measurement again.
///
/// One test holds a **bound** on it rather than the value, and only since the peak test was
/// written: putting back the 4096 squares that cost 244 times one query now fails
/// `a_smaller_square_holds_less_of_the_answer_at_a_time`, because a default already cut that fine
/// leaves a tenth of the side nothing to tighten. Lowering the count passes. An earlier wording
/// here said no test holds the number *and* that a mutation pass confirmed it by surviving, which
/// was true when written and false one commit later.
pub const SQUARES_PER_AXIS: u64 = 4;

/// What the cursor's shared cache may hold. One mebibyte, measured: more buys nothing.
const CACHE_BYTES: u64 = 1 << 20;

/// Squares needed to cover `extent` in steps of `side`, and never none: a region of no width is
/// one square wide, so that a question about it is asked rather than skipped.
fn steps(extent: u64, side: u64) -> u64 {
    extent.div_ceil(side.max(1)).max(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x0: i64, y0: i64, x1: i64, y1: i64) -> Rect {
        Rect {
            min: Point::new(x0, y0),
            max: Point::new(x1, y1),
        }
    }

    /// The property the budgeted walk terminates on, held here rather than in the integration
    /// tests because a failure of it is a **hang** and not a wrong answer: with the halves sharing
    /// `mid` instead of taking `mid` and `mid + 1`, a box one unit across yields a part equal to
    /// itself and the work list never empties. The suite then stops saying anything at all, which
    /// is the worst way for a test to fail.
    #[test]
    fn every_part_is_strictly_smaller_than_what_it_came_from() {
        for r in [
            rect(0, 0, 1, 1),
            rect(0, 0, 2, 2),
            rect(-7, 3, 8, 4),
            rect(0, 0, 1, 0),
            rect(i64::MIN, i64::MIN, i64::MAX, i64::MAX),
        ] {
            for q in halves(r) {
                assert!(
                    q.width() <= r.width() && q.height() <= r.height(),
                    "{q:?} is not inside {r:?}"
                );
                assert!(
                    q.width() < r.width() || q.height() < r.height(),
                    "{q:?} is no smaller than {r:?}, so the work list would never empty"
                );
                assert!(
                    q.min.x <= q.max.x && q.min.y <= q.max.y,
                    "{q:?} is inverted"
                );
            }
        }
    }

    /// A box no cut divides yields nothing, which is what stops the recursion rather than a depth
    /// limit, and is the floor a budget cannot be held below.
    #[test]
    fn a_single_unit_box_yields_no_parts() {
        assert!(halves(rect(5, 5, 5, 5)).is_empty());
        assert!(!halves(rect(5, 5, 6, 5)).is_empty());
        // Thin in x, so the cut has to fall on the other axis rather than nowhere.
        assert!(!halves(rect(5, 5, 5, 9)).is_empty());
    }

    /// The parts must **cover** the box and not overlap: a point of the box belongs to exactly
    /// one of them, which is what makes the ownership rule send each polygon once.
    #[test]
    fn the_parts_partition_the_box() {
        let r = rect(0, 0, 7, 5);
        let parts = halves(r);
        for x in r.min.x..=r.max.x {
            for y in r.min.y..=r.max.y {
                let p = Point::new(x, y);
                let holding = parts.iter().filter(|q| q.contains(p)).count();
                assert_eq!(holding, 1, "{p:?} is in {holding} of the parts");
            }
        }
    }

    /// What a capped walk **holds** is the bound, and it is not observable from outside the
    /// crate: the polygons of a capped square are thrown away, so a walk that held half again
    /// the budget before stopping looks identical to one that did not. Hence a unit test on the
    /// walk itself.
    ///
    /// Counting after keeping a polygon lets one polygon carry the total past the budget - with
    /// 200-point polygons and a cap of 900 the walk holds 1,000 - so the check has to
    /// ask whether the polygon *would* fit, and the only thing that may exceed the budget is a
    /// single polygon nothing can divide.
    #[test]
    fn a_capped_walk_holds_the_budget_and_not_the_budget_plus_a_polygon() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("stairs.oas");
        std::fs::write(&src, staircases(40, 50)).unwrap();
        let (index, _) = crate::open_or_build(
            &src,
            None,
            &crate::build::IndexOptions::default(),
            &mut |_| {},
        )
        .unwrap();
        let cell = index.top_cells()[0];
        let region = index.cell(cell).unwrap().bbox.unwrap();

        // Not a multiple of the 200 points a polygon here holds, which is the ordinary case and
        // the only one where counting after the fact can be seen: a cap of 1,000 happens to fall
        // exactly on a polygon boundary and hides the overshoot.
        let cap = 900u64;
        let cursor = ShapeChunks::with_budget(cell, region, cap);
        let walked = cursor.walk(&index, region, Some(cap), &Owner::Square(region));
        let held: usize = walked.kept.iter().map(|(_, p)| p.len()).sum();
        assert!(
            matches!(walked.end, End::Capped),
            "the fixture must be too full for the cap, or nothing is being tested"
        );
        assert!(
            held as u64 <= cap,
            "a capped walk held {held} points against a cap of {cap}"
        );
    }

    /// `count` staircase polygons of `treads` treads, so each holds about `4 * treads` points -
    /// the shape the public corpus has none of and the format allows.
    fn staircases(count: i64, treads: i64) -> Vec<u8> {
        use rectilis_oasis::{
            Cell, Element, NameMode, OasisLibrary, Polygon, Validation, WriteOptions, write_oasis,
        };
        let mut els = Vec::new();
        for k in 0..count {
            let (ox, oy) = (1_000 * (k % 10), 1_000 * (k / 10));
            let mut points = Vec::new();
            for t in 0..treads {
                points.push(Point::new(ox + t * 4, oy + t * 4));
                points.push(Point::new(ox + t * 4 + 4, oy + t * 4));
                points.push(Point::new(ox + t * 4 + 4, oy + t * 4 + 4));
            }
            for t in (0..treads).rev() {
                points.push(Point::new(ox + t * 4, oy + t * 4 + 8));
            }
            els.push(Element::Polygon(Polygon {
                layer: 1,
                datatype: 0,
                points,
                repetition: None,
                properties: vec![],
            }));
        }
        let lib = OasisLibrary {
            version: "1.0".into(),
            unit: 1000.0,
            cells: vec![Cell {
                name: "TOP".into(),
                elements: els,
                properties: vec![],
                name_properties: vec![],
            }],
            layer_names: vec![],
            properties: vec![],
            name_table_properties: vec![],
            table_offsets: None,
            was_gzipped: false,
        };
        let mut bytes = Vec::new();
        write_oasis(
            &lib,
            &WriteOptions {
                names: NameMode::Inline,
                strict: false,
                cblocks: false,
                validation: Validation::Crc32,
                table_offsets_in_end: false,
                use_modal: false,
            },
            &mut bytes,
        )
        .unwrap();
        bytes
    }
}
