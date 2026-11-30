// SPDX-License-Identifier: MIT OR Apache-2.0
//! What is under a point: the shapes and placements a click lands on, each with the chain of
//! placements from the top cell down to the cell that holds it.
//!
//! [`Index::pick`] walks down from the top with one [`ResultForm::Hierarchical`] query per cell
//! it enters, each over the same small region around the point (the point and the tolerance), so
//! a pick reads what a tile query of that region would: the tiles and instance blocks the region
//! meets and no others. Each query hands back the cell's own polygons, in the top's coordinates,
//! and its placements whose box meets the region. A polygon is a hit when it contains the point
//! (an exact even-odd test, its outline included, the rule the picture is drawn by) or its outline
//! comes within the tolerance. A placement's copies are found by the index arithmetic of its
//! repetition, without listing a grid, and each copy whose box comes within the tolerance is
//! entered, at most [`Pick::depth`] levels down. A copy at the depth limit, and a copy entered
//! that held nothing under the point, is a hit as a placement, with its box.
//!
//! **Bounds.** Every copy of a placement the pick tries counts against
//! [`QueryOptions::max_instances`], over the whole pick, and each query it runs is held to what
//! is left of it, for the placements it hands back and the copies of shapes it tries. Past it the
//! pick stops and says so ([`Picked::truncated`]), keeping what it found. It also stops after
//! [`PICK_POLYGONS`] polygons.
//! What it costs is set by the region and these limits, never by the size of the cells it walks
//! through. A cancel ends it early ([`Picked::cancelled`]).
//!
//! **Measuring.** [`Index::measure_at`] (and [`measure_with`] over any source of queries) is the
//! width or the gap at a point on each layer asked for, with the two edges facing across it, in
//! the metric the width and spacing rules use ([`rectilis_geom::Region::width_at`]). Every
//! surface measures through it: Python, C and `rectilis measure` with `measure_at`, and the
//! viewer's `W` with `measure_with` over its own source.
use std::num::NonZeroU64;

use rectilis_geom::{Point, Polygon, Rect, Transform};

use crate::error::IndexError;
use crate::model::{CancelFlag, CellId, Control, LayerKey, Placement, Rep};
use crate::query::{
    INSTANCES_TESTED, LayerFilter, MAX_WALK_DEPTH, Query, QueryContext, QueryEvent, QueryOptions,
    QuerySink, QueryStats, RepeatedShape, ResultForm, ShapeBatch, cell_region_of, grid_index_range,
};
use crate::reader::Index;

/// The most polygons one pick looks at before it stops.
pub const PICK_POLYGONS: u64 = 100_000;

/// What to pick: the point, how near counts, how deep and on which layers.
#[derive(Clone, Debug)]
pub struct Pick {
    /// The cell the point is in, which is where the walk starts.
    pub top: CellId,
    /// The point, in the top cell's coordinates.
    pub at: Point,
    /// How far from the point a shape's outline or a placement's box may be, in database units.
    pub tolerance: u64,
    /// The levels below the top that are entered: 0 is the top's own shapes, with its
    /// placements as boxes.
    pub depth: u32,
    /// Which layers' shapes count.
    pub layers: LayerFilter,
}

/// Which copy of a placement's repetition a step goes through.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RepCopy {
    /// The placement has no repetition.
    Single,
    /// Copy `(col, row)` of a grid, at `col * col_step + row * row_step`.
    Grid {
        /// The column index, from 0.
        col: u64,
        /// The row index, from 0.
        row: u64,
    },
    /// The copy of an explicit repetition at this offset.
    Listed(Point),
}

/// The offset copy `copy` of a repetition `rep` stands at, when `rep` has that copy.
pub fn copy_offset(rep: Option<&Rep>, copy: RepCopy) -> Option<Point> {
    match (rep, copy) {
        (None, RepCopy::Single) => Some(Point::new(0, 0)),
        (
            Some(Rep::Grid {
                cols,
                rows,
                col_step,
                row_step,
            }),
            RepCopy::Grid { col, row },
        ) if col < *cols && row < *rows => {
            // One axis of `col * col_step + row * row_step`.
            let at =
                |c: i64, r: i64| i128::from(c) * i128::from(col) + i128::from(r) * i128::from(row);
            let x = i64::try_from(at(col_step.x, row_step.x)).ok()?;
            let y = i64::try_from(at(col_step.y, row_step.y)).ok()?;
            Some(Point::new(x, y))
        }
        (Some(Rep::Explicit(offsets)), RepCopy::Listed(o)) if offsets.contains(&o) => Some(o),
        _ => None,
    }
}

/// One placement on the way from the top down to what was picked.
#[derive(Clone, Debug, PartialEq)]
pub struct PathStep {
    /// The cell that places it.
    pub parent: CellId,
    /// The cell placed.
    pub cell: CellId,
    /// Where and how the cell sits in its parent, before the repetition moves it.
    pub placement: Placement,
    /// Which copy of the repetition, if it has one.
    pub copy: RepCopy,
    /// From the placed cell's coordinates to the top cell's, through every step above.
    pub transform: Transform,
}

/// What a hit is.
#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    /// A polygon of a cell.
    Shape {
        /// The layer and datatype it is on.
        key: LayerKey,
        /// Its outline, in the top cell's coordinates.
        polygon: Polygon,
    },
    /// A copy of a placed cell: at the depth limit, or holding nothing under the point. The
    /// cell is the last step's.
    Placement,
}

/// One thing under the point.
#[derive(Clone, Debug, PartialEq)]
pub struct PickHit {
    /// A shape, or a placement.
    pub target: Target,
    /// The placements from the top down: empty for a shape of the top itself; for a placement,
    /// the last step is that placement.
    pub path: Vec<PathStep>,
    /// Its box, in the top cell's coordinates.
    pub bbox: Rect,
    /// Twice its area in square database units, in the top cell's coordinates: exact for a
    /// polygon, whose area may be a half. A placement's is its box's.
    pub area2: u128,
    /// How far the point is from it, in database units rounded up: 0 inside it.
    pub distance: u64,
}

impl PickHit {
    /// The cell that holds the shape, or the cell placed.
    pub fn cell(&self, top: CellId) -> CellId {
        self.path.last().map_or(top, |s| s.cell)
    }

    /// Its area in square database units.
    pub fn area(&self) -> f64 {
        self.area2 as f64 / 2.0
    }
}

/// What a pick found.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Picked {
    /// The hits, nearest first; among those as near, shapes before placements and then the
    /// smaller first, so that a via picked on a wide plate comes before the plate.
    pub hits: Vec<PickHit>,
    /// Copies of placements tried, against [`QueryOptions::max_instances`].
    pub tested: u64,
    /// The pick stopped at its limits, so there may be more under the point than it found.
    pub truncated: bool,
    /// The pick was cancelled before it finished.
    pub cancelled: bool,
}

impl Index {
    /// What is under `pick.at`, nearest first. Queries run with `opts` and `ctx`, exact and with
    /// every copy of a shape one by one (`keep_repetitions` is off); see the [module
    /// documentation](crate::pick) for how far a pick goes and what it costs. A cell `ctx` hides
    /// is not picked, nor is anything in it, so a hit never leads into one; `ctx.context` is not
    /// used, since a pick is of everything drawn, dimmed or not.
    pub fn pick(
        &self,
        pick: &Pick,
        opts: &QueryOptions,
        ctx: QueryContext<'_>,
    ) -> Result<Picked, IndexError> {
        let r = i64::try_from(pick.tolerance).unwrap_or(i64::MAX);
        let p = pick.at;
        let mut walk = Walk {
            idx: self,
            pick,
            opts: QueryOptions {
                keep_repetitions: 0,
                ..*opts
            },
            ctx: QueryContext {
                context: None,
                ..ctx
            },
            region: Rect {
                min: Point::new(p.x.saturating_sub(r), p.y.saturating_sub(r)),
                max: Point::new(p.x.saturating_add(r), p.y.saturating_add(r)),
            },
            limit: opts.max_depth.min(MAX_WALK_DEPTH),
            polygons: 0,
            out: Picked::default(),
        };
        let mut path = Vec::new();
        walk.cell(pick.top, Transform::IDENTITY, &mut path, 0)?;
        let mut out = walk.out;
        out.hits.sort_by(|a, b| {
            let placed = |h: &PickHit| matches!(h.target, Target::Placement);
            a.distance
                .cmp(&b.distance)
                .then(placed(a).cmp(&placed(b)))
                .then(a.area2.cmp(&b.area2))
        });
        Ok(out)
    }
}

struct Walk<'a> {
    idx: &'a Index,
    pick: &'a Pick,
    opts: QueryOptions,
    ctx: QueryContext<'a>,
    region: Rect,
    limit: u32,
    polygons: u64,
    out: Picked,
}

impl Walk<'_> {
    fn over(&self) -> bool {
        self.out.truncated || self.out.cancelled
    }

    fn left(&self) -> u64 {
        self.opts.max_instances.saturating_sub(self.out.tested)
    }

    /// Takes one from the instance budget; `false`, and the pick truncated, when none is left.
    fn spend(&mut self) -> bool {
        if self.left() == 0 {
            self.out.truncated = true;
            return false;
        }
        self.out.tested += 1;
        true
    }

    /// Picks in `cell`, placed in the top by `t` through `path`, at `level`. Whether anything
    /// under the point was found in it.
    fn cell(
        &mut self,
        cell: CellId,
        t: Transform,
        path: &mut Vec<PathStep>,
        level: u32,
    ) -> Result<bool, IndexError> {
        let q = Query {
            top: cell,
            transform: t,
            region: Some(self.region),
            layers: self.pick.layers.clone(),
            depth: 0,
            min_feature: 0,
            form: ResultForm::Hierarchical,
            texts: false,
        };
        let opts = QueryOptions {
            max_instances: self.left(),
            ..self.opts
        };
        let (at, tolerance) = (self.pick.at, self.pick.tolerance);
        let before = self.out.hits.len();
        let mut placed = Vec::new();
        let mut more = false;
        let (hits, polygons) = (&mut self.out.hits, &mut self.polygons);
        let room = opts.max_instances;
        let result = self
            .idx
            .query_with(&q, &opts, self.ctx, &mut |e: QueryEvent| {
                match e {
                    QueryEvent::Shapes(b) => {
                        for k in 0..b.starts.len().saturating_sub(1) {
                            if *polygons >= PICK_POLYGONS {
                                more = true;
                                return Control::Stop;
                            }
                            *polygons += 1;
                            let pts = &b.points[b.starts[k] as usize..b.starts[k + 1] as usize];
                            let Some(distance) =
                                polygon_distance(pts, at).filter(|&d| d <= tolerance)
                            else {
                                continue;
                            };
                            let polygon = Polygon {
                                points: pts.to_vec(),
                            };
                            let Some(bbox) = polygon.bbox() else { continue };
                            hits.push(PickHit {
                                area2: polygon.area2().unsigned_abs(),
                                target: Target::Shape {
                                    key: b.key,
                                    polygon,
                                },
                                path: path.clone(),
                                bbox,
                                distance,
                            });
                        }
                    }
                    QueryEvent::Instances(v) => {
                        for h in v {
                            // Each costs at least one copy, so no more are kept than can be tried.
                            if placed.len() as u64 >= room {
                                more = true;
                                return Control::Stop;
                            }
                            placed.push(h);
                        }
                    }
                    _ => {}
                }
                Control::Continue
            });
        match result {
            Ok(stats) => self.out.cancelled |= stats.cancelled,
            Err(IndexError::BudgetExceeded { what }) if what == INSTANCES_TESTED => more = true,
            Err(e) => return Err(e),
        }
        for h in placed {
            if self.over() {
                break;
            }
            let child = self.idx.cell(h.cell)?;
            let Some(cbox) = child.bbox.filter(|_| !child.ghost) else {
                continue;
            };
            // The copies are found in the parent's coordinates, where the repetition is.
            let base = h.placement.transform(Point::new(0, 0)).apply_rect(&cbox);
            let near = cell_region_of(&t, &self.region).map(|(wide, _)| wide);
            for (copy, off) in self.copies(base.as_ref(), h.rep.as_ref(), near.as_ref()) {
                let ct = h.placement.transform(off).then(&t);
                let Some(bbox) = ct.apply_rect(&cbox) else {
                    continue;
                };
                let distance = rect_distance(&bbox, at);
                if distance > tolerance {
                    continue;
                }
                path.push(PathStep {
                    parent: cell,
                    cell: h.cell,
                    placement: h.placement,
                    copy,
                    transform: ct,
                });
                let found = if level >= self.pick.depth {
                    false
                } else if level + 1 > self.limit {
                    return Err(IndexError::DepthExceeded { limit: self.limit });
                } else {
                    self.cell(h.cell, ct, path, level + 1)?
                };
                if !found && !self.over() {
                    self.out.hits.push(PickHit {
                        target: Target::Placement,
                        path: path.clone(),
                        bbox,
                        area2: bbox.area().saturating_mul(2),
                        distance,
                    });
                }
                path.pop();
                if self.over() {
                    break;
                }
            }
        }
        self.out.truncated |= more;
        Ok(self.out.hits.len() > before)
    }

    /// The copies of a repetition whose box (`base` moved by the copy's offset, in the parent's
    /// coordinates) may meet `near`, each taken from the instance budget. A grid is not listed:
    /// only its index range over `near` is tried.
    fn copies(
        &mut self,
        base: Option<&Rect>,
        rep: Option<&Rep>,
        near: Option<&Rect>,
    ) -> Vec<(RepCopy, Point)> {
        let mut out = Vec::new();
        match rep {
            None => {
                if self.spend() {
                    out.push((RepCopy::Single, Point::new(0, 0)));
                }
            }
            Some(Rep::Explicit(offsets)) => {
                for &o in offsets {
                    if !self.spend() {
                        break;
                    }
                    let moved = base.and_then(|b| b.translate(o.x, o.y));
                    if near.is_none_or(|n| moved.is_none_or(|m| m.intersects(n))) {
                        out.push((RepCopy::Listed(o), o));
                    }
                }
            }
            Some(
                grid @ Rep::Grid {
                    cols,
                    rows,
                    col_step,
                    row_step,
                },
            ) => {
                let range = base
                    .zip(near)
                    .and_then(|(b, n)| grid_index_range(b, grid, n));
                let (cs, rs) = range.map_or((0..*cols, 0..*rows), |r| (r.cols, r.rows));
                'grid: for col in cs {
                    for row in rs.clone() {
                        if !self.spend() {
                            break 'grid;
                        }
                        let at = |c: i64, r: i64| {
                            i128::from(col)
                                .checked_mul(i128::from(c))?
                                .checked_add(i128::from(row).checked_mul(i128::from(r))?)
                                .and_then(|v| i64::try_from(v).ok())
                        };
                        let (Some(x), Some(y)) =
                            (at(col_step.x, row_step.x), at(col_step.y, row_step.y))
                        else {
                            continue;
                        };
                        out.push((RepCopy::Grid { col, row }, Point::new(x, y)));
                    }
                }
            }
        }
        out
    }
}

/// The distance from `p` to the box, rounded up: 0 inside it or on its edge.
fn rect_distance(r: &Rect, p: Point) -> u64 {
    let gap = |lo: i64, hi: i64, v: i64| {
        let (lo, hi, v) = (i128::from(lo), i128::from(hi), i128::from(v));
        (lo - v).max(v - hi).max(0) as f64
    };
    let (dx, dy) = (gap(r.min.x, r.max.x, p.x), gap(r.min.y, r.max.y, p.y));
    round_up(dx.hypot(dy))
}

fn round_up(d: f64) -> u64 {
    if d.is_finite() {
        d.ceil() as u64
    } else {
        u64::MAX
    }
}

/// The distance from `p` to the segment `a`-`b`.
fn segment_distance(a: Point, b: Point, p: Point) -> f64 {
    let (ax, ay) = (a.x as f64, a.y as f64);
    let (dx, dy) = (b.x as f64 - ax, b.y as f64 - ay);
    let (wx, wy) = (p.x as f64 - ax, p.y as f64 - ay);
    let len2 = dx * dx + dy * dy;
    let t = if len2 > 0.0 {
        ((wx * dx + wy * dy) / len2).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (wx - t * dx).hypot(wy - t * dy)
}

/// The distance from `p` to the polygon `pts`, rounded up: 0 inside it or on its outline. `None`
/// for a polygon with no points.
fn polygon_distance(pts: &[Point], p: Point) -> Option<u64> {
    if pts.is_empty() {
        return None;
    }
    if rectilis_geom::ring_contains(pts, p) {
        return Some(0);
    }
    let n = pts.len();
    let d = (0..n)
        .map(|i| segment_distance(pts[i], pts[(i + 1) % n], p))
        .fold(f64::INFINITY, f64::min);
    Some(round_up(d))
}

// ---------------------------------------------------------------------------------------
// The width or the gap at a point.
// ---------------------------------------------------------------------------------------

/// How far round the point the first look at a layer reaches, in database units, before it
/// doubles.
pub const FIRST_LOOK: u64 = 1_024;

/// How far [`Index::measure_at`] looks by default, in database units: 131 micrometres at a
/// nanometre grid. A gap open to empty space is read out to here before it is called
/// [`Unmeasured::BeyondReach`], and what that costs grows with the square of it.
pub const MEASURE_REACH: NonZeroU64 = NonZeroU64::new(1 << 17).unwrap();

/// The memory the polygons one look of a measure reads may take under a memory budget of
/// `budget` bytes: an eighth of it, as a flat query's block takes, which every surface that is
/// given a budget uses for [`MeasureAt::max_bytes`].
pub const fn measure_bytes(budget: u64) -> u64 {
    budget / 8
}

/// What one polygon read for a measure is charged: its points and its own record.
fn polygon_bytes(points: usize) -> u64 {
    let point = std::mem::size_of::<Point>() as u64;
    (points as u64)
        .saturating_mul(point)
        .saturating_add(std::mem::size_of::<Polygon>() as u64)
}

/// What to measure: the point, on which layers, how deep, and how far to look.
#[derive(Clone, Debug)]
pub struct MeasureAt {
    /// The cell the point is in, which is where the walk starts.
    pub top: CellId,
    /// The point, in the top cell's coordinates. What is measured is the unit cell from it to
    /// one more on both axes, as [`rectilis_geom::Region::width_at`] says.
    pub at: Point,
    /// Which layers are measured: the ones listed, or every layer with a shape within
    /// [`FIRST_LOOK`] of the point.
    pub layers: LayerFilter,
    /// The levels below the top whose shapes count: 0 is the top's own shapes.
    pub depth: u32,
    /// The widest width or gap looked for, in database units. Past it a layer is
    /// [`Unmeasured::BeyondReach`]. At least one: a reach of nothing looks for nothing, so every
    /// surface refuses 0 as `invalid_argument` rather than reading it as a default.
    pub reach: NonZeroU64,
    /// The most memory the polygons of one look may take, in bytes, counted as they are read
    /// ([`measure_bytes`] of the memory budget on every surface). Past it the measure fails with
    /// `BudgetExceeded`.
    pub max_bytes: u64,
}

/// Which side of a layer's edges the point is on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum PairKind {
    /// Inside a shape: the distance is the layer's width there.
    Width,
    /// Outside every shape: the distance is the gap.
    Gap,
}

/// The nearest pair of facing edges round a point on one layer, and how far apart they are. Each
/// edge is cut to the square the answer was read in, which reaches past the point by more than
/// `distance` on every side and by at least [`FIRST_LOOK`] or the reach, the less; an edge that
/// runs on past it is given only as far as that square.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EdgePair {
    /// The edge on the left or below, its lower end first, in the top cell's coordinates.
    pub first: [Point; 2],
    /// The edge on the right or above, its lower end first.
    pub second: [Point; 2],
    /// How far apart they are, in database units: the width or the gap, in the metric the width
    /// and spacing rules use, so the point lies in `narrower_than(distance + 1)` and not in
    /// `narrower_than(distance)` (or the same of `gaps_narrower_than`).
    pub distance: u64,
    /// A width or a gap.
    pub kind: PairKind,
    /// The layer measured.
    pub layer: LayerKey,
}

/// Why a layer asked for was not measured.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unmeasured {
    /// A shape near the point has an edge that is neither horizontal nor vertical, and the
    /// measure is rectilinear.
    OffAxis,
    /// The width or the gap is wider than [`MeasureAt::reach`], or the layer has nothing near
    /// enough to bound it.
    BeyondReach,
}

/// What a measure found.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Measured {
    /// One pair per layer measured: widths first, then the nearer, then by layer.
    pub pairs: Vec<EdgePair>,
    /// The layers that could not be measured, and why, by layer.
    pub unmeasured: Vec<(LayerKey, Unmeasured)>,
    /// A cancel ended it, so a layer may be missing from both lists.
    pub cancelled: bool,
}

/// What [`facing`] found at a point: a pair, a reason it found none, or that a cancel ended it.
enum Faced {
    Found(PairKind, rectilis_geom::Facing),
    Not(Unmeasured),
    Cancelled,
}

impl Index {
    /// The width or the gap at `m.at` on each layer `m.layers` names, with the edges facing
    /// across it. Queries run with `opts` and `ctx`, exact and with every copy one by one; see
    /// [`measure_with`] for how far it reads.
    pub fn measure_at(
        &self,
        m: &MeasureAt,
        opts: &QueryOptions,
        ctx: QueryContext<'_>,
    ) -> Result<Measured, IndexError> {
        let opts = QueryOptions {
            keep_repetitions: 0,
            ..*opts
        };
        measure_with(m, ctx.cancel, &mut |q, sink| {
            self.query_with(q, &opts, ctx, sink)
        })
    }
}

/// [`Index::measure_at`] over any source of queries: `query` answers a flat, exact query into a
/// sink, as [`Index::query_with`] does or a viewer's preview does.
///
/// Each layer is read in a square round the point, [`FIRST_LOOK`] on each side to begin with,
/// with every shape that meets it whole. A width or gap `d` found in a square reaching `h` past
/// the point is the answer when `d < h`: every square of side `d + 1` that covers the point then
/// lies inside what was read, so nothing outside could have made it wider. Otherwise the square
/// doubles, up to [`MeasureAt::reach`]. So the cost is set by the width or gap measured, not by
/// the layer.
///
/// The polygons of each look are held to [`MeasureAt::max_bytes`] as they are read. A read that
/// `query` says was cancelled ends the measure, and `cancel` is asked between the steps of each
/// search, so a cancel ends it with [`Measured::cancelled`] set and what it had found; `query`
/// is expected to hear the same flag.
pub fn measure_with(
    m: &MeasureAt,
    cancel: Option<&CancelFlag>,
    query: &mut dyn FnMut(&Query, &mut dyn QuerySink) -> Result<QueryStats, IndexError>,
) -> Result<Measured, IndexError> {
    let mut out = Measured::default();
    let reach = m.reach.get();
    let first = FIRST_LOOK.min(reach);
    let Some(window) = look(m.at, first) else {
        if let LayerFilter::Only(keys) = &m.layers {
            out.unmeasured = sorted_keys(keys)
                .into_iter()
                .map(|k| (k, Unmeasured::BeyondReach))
                .collect();
        }
        return Ok(out);
    };
    let (mut seen, cancelled) = read(m, &m.layers, window, query)?;
    if cancelled {
        out.cancelled = true;
        return Ok(out);
    }
    let keys = match &m.layers {
        LayerFilter::Only(keys) => sorted_keys(keys),
        LayerFilter::All => seen.keys().copied().collect(),
    };
    for key in keys {
        let mut polys = seen.remove(&key).unwrap_or_default();
        let (mut h, mut window) = (first, window);
        loop {
            match facing(&polys, m.at, window, cancel) {
                Faced::Cancelled => {
                    out.cancelled = true;
                    return Ok(sort(out));
                }
                Faced::Not(why) => {
                    out.unmeasured.push((key, why));
                    break;
                }
                Faced::Found(kind, f) if f.distance < h => {
                    out.pairs.push(EdgePair {
                        first: f.first,
                        second: f.second,
                        distance: f.distance,
                        kind,
                        layer: key,
                    });
                    break;
                }
                Faced::Found(..) => {}
            }
            let next = h.saturating_mul(2).min(reach);
            let wider = (next > h).then(|| look(m.at, next)).flatten();
            let Some(w) = wider else {
                out.unmeasured.push((key, Unmeasured::BeyondReach));
                break;
            };
            // What the narrower look read is let go of before the wider one is read.
            drop(std::mem::take(&mut polys));
            let (mut got, cancelled) = read(m, &LayerFilter::Only(vec![key]), w, query)?;
            if cancelled {
                out.cancelled = true;
                return Ok(sort(out));
            }
            polys = got.remove(&key).unwrap_or_default();
            (h, window) = (next, w);
        }
    }
    Ok(sort(out))
}

fn sorted_keys(keys: &[LayerKey]) -> Vec<LayerKey> {
    let mut keys = keys.to_vec();
    keys.sort_unstable();
    keys.dedup();
    keys
}

fn sort(mut out: Measured) -> Measured {
    out.pairs
        .sort_by_key(|p| (p.kind, p.distance, p.layer.layer, p.layer.datatype));
    out.unmeasured.sort_by_key(|(k, _)| *k);
    out
}

/// The square reaching `h` past the cell at `at` on every side: from `at - h` to `at + 1 + h`.
fn look(at: Point, h: u64) -> Option<Rect> {
    let h = i64::try_from(h).ok()?;
    Some(Rect {
        min: Point::new(at.x.checked_sub(h)?, at.y.checked_sub(h)?),
        max: Point::new(
            at.x.checked_add(1)?.checked_add(h)?,
            at.y.checked_add(1)?.checked_add(h)?,
        ),
    })
}

/// The polygons on `layers` that meet `window`, by layer, and whether a cancel ended the read;
/// `BudgetExceeded` once they take more than [`MeasureAt::max_bytes`].
fn read(
    m: &MeasureAt,
    layers: &LayerFilter,
    window: Rect,
    query: &mut dyn FnMut(&Query, &mut dyn QuerySink) -> Result<QueryStats, IndexError>,
) -> Result<(std::collections::BTreeMap<LayerKey, Vec<Polygon>>, bool), IndexError> {
    let q = Query {
        top: m.top,
        transform: Transform::IDENTITY,
        region: Some(window),
        layers: layers.clone(),
        depth: m.depth,
        // Exact, no level of detail: the measure is of the shapes as they are.
        min_feature: 0,
        form: ResultForm::Flat,
        texts: false,
    };
    let mut by_layer: std::collections::BTreeMap<LayerKey, Vec<Polygon>> = Default::default();
    let mut held: u64 = 0;
    let mut over = false;
    // Whether the batch fitted the budget; past it nothing more is kept.
    let mut take = |b: &ShapeBatch| -> bool {
        let into = by_layer.entry(b.key).or_default();
        for w in b.starts.windows(2) {
            let points = &b.points[w[0] as usize..w[1] as usize];
            held = held.saturating_add(polygon_bytes(points.len()));
            if held > m.max_bytes {
                return false;
            }
            into.push(Polygon {
                points: points.to_vec(),
            });
        }
        true
    };
    let stats = query(&q, &mut |e: QueryEvent| {
        let fitted = match e {
            QueryEvent::Shapes(b) => take(&b),
            QueryEvent::Repeated(r) => take(&r.to_batch()),
            _ => true,
        };
        if fitted {
            Control::Continue
        } else {
            over = true;
            Control::Stop
        }
    })?;
    if over {
        return Err(IndexError::BudgetExceeded {
            what: "the polygons a measure reads round its point",
        });
    }
    Ok((by_layer, stats.cancelled))
}

/// The width or the gap at `at` among `polys`, measured inside `window`.
///
/// Each polygon is cut to the window before the merge, so a slanted edge counts only where it
/// lies inside: a chamfer far along the same ring leaves a straight side measured.
fn facing(polys: &[Polygon], at: Point, window: Rect, cancel: Option<&CancelFlag>) -> Faced {
    let inside: Vec<Polygon> = polys
        .iter()
        .filter_map(|p| rectilis_geom::clip_polygon_to_rect(&p.points, &window))
        .map(|points| Polygon { points })
        .collect();
    // What is left is cut to the window, so an edge the rectilinear merge refuses is a slanted
    // one inside it.
    let Ok(region) = rectilis_geom::merge(&inside) else {
        return Faced::Not(Unmeasured::OffAxis);
    };
    let mut stop = || cancel.is_some_and(CancelFlag::is_cancelled);
    let width = match region.width_at_or_stop(at, window, &mut stop) {
        Ok(width) => width,
        Err(_) => return Faced::Cancelled,
    };
    if let Some(f) = width {
        return Faced::Found(PairKind::Width, f);
    }
    match region.gap_at_or_stop(at, window, &mut stop) {
        Ok(Some(f)) => Faced::Found(PairKind::Gap, f),
        Ok(None) => Faced::Not(Unmeasured::BeyondReach),
        Err(_) => Faced::Cancelled,
    }
}

// ---------------------------------------------------------------------------------------
// Snapping a point to the geometry near it.
// ---------------------------------------------------------------------------------------

/// The most polygons a snap looks at before it stops.
pub const SNAP_POLYGONS: u64 = 10_000;

/// What a point snapped to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SnapKind {
    /// A shape's corner.
    Vertex,
    /// The nearest point of a shape's edge.
    Edge,
    /// Nothing within the radius: the point's own database unit.
    Dbu,
}

/// Where a point snapped to, and what it landed on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Snapped {
    /// The point itself, in database units.
    pub at: Point,
    /// What it snapped to.
    pub kind: SnapKind,
}

/// What to snap: the point, how far to look, and what counts.
#[derive(Clone, Debug)]
pub struct Snap {
    /// The cell the point is in, which is where the walk starts.
    pub top: CellId,
    /// The point, in the top cell's coordinates.
    pub at: Point,
    /// How far from it to look, in database units.
    pub radius: f64,
    /// Which layers' shapes count.
    pub layers: LayerFilter,
    /// The levels below the top whose shapes count.
    pub depth: u32,
}

/// Keeps the better of `best` and `(d, p)`: the nearer, ties to the smaller `(x, y)`.
fn better(best: &mut Option<(i128, Point)>, d: i128, p: Point) {
    let key = |(d, p): (i128, Point)| (d, p.x, p.y);
    if best.is_none_or(|b| key((d, p)) < key(b)) {
        *best = Some((d, p));
    }
}

/// Picks the point a snap lands on from the polygons it is shown, in any order: the nearest
/// vertex within the radius, else the nearest point of an edge within it, else the point's own
/// database unit. All of it exact, through [`rectilis_geom::distance2`] and
/// [`rectilis_geom::nearest_on_segment`].
#[derive(Clone, Debug)]
pub struct SnapFinder {
    pointer: Point,
    radius2: i128,
    vertex: Option<(i128, Point)>,
    edge: Option<(i128, Point)>,
    polygons: u64,
    truncated: bool,
}

impl SnapFinder {
    /// Snaps `pointer` to what is within `radius` database units of it.
    pub fn new(pointer: Point, radius: f64) -> SnapFinder {
        let r2 = radius * radius;
        let radius2 = if r2.is_nan() || r2 <= 0.0 {
            0
        } else if r2 >= i128::MAX as f64 {
            i128::MAX
        } else {
            r2 as i128
        };
        SnapFinder {
            pointer,
            radius2,
            vertex: None,
            edge: None,
            polygons: 0,
            truncated: false,
        }
    }

    /// Looks at one polygon, its points in order (the last joins the first). `Stop` once
    /// [`SNAP_POLYGONS`] have been looked at: that polygon and any after it are not.
    pub fn polygon(&mut self, pts: &[Point]) -> Control {
        if self.polygons >= SNAP_POLYGONS {
            self.truncated = true;
            return Control::Stop;
        }
        self.polygons += 1;
        let p = self.pointer;
        let n = pts.len();
        for (i, &a) in pts.iter().enumerate() {
            if let Some(d) = rectilis_geom::distance2(p, a).filter(|&d| d <= self.radius2) {
                better(&mut self.vertex, d, a);
            }
            // A polygon of two points has the one edge.
            if n < 2 || (n == 2 && i == 1) {
                continue;
            }
            let on = rectilis_geom::nearest_on_segment(p, a, pts[(i + 1) % n]);
            if let Some(d) = rectilis_geom::distance2(p, on).filter(|&d| d <= self.radius2) {
                better(&mut self.edge, d, on);
            }
        }
        Control::Continue
    }

    /// Looks at every polygon of a batch.
    pub fn batch(&mut self, b: &ShapeBatch) -> Control {
        for k in 0..b.starts.len() {
            let start = b.starts[k] as usize;
            let end = b.starts.get(k + 1).map_or(b.points.len(), |&e| e as usize);
            let Some(pts) = b.points.get(start..end).filter(|p| !p.is_empty()) else {
                continue;
            };
            if self.polygon(pts) == Control::Stop {
                return Control::Stop;
            }
        }
        Control::Continue
    }

    /// Looks at every copy of a repeated shape, one by one; a copy outside `i64` is skipped.
    pub fn repeated(&mut self, r: &RepeatedShape) -> Control {
        let mut moved = Vec::with_capacity(r.points.len());
        for off in r.offsets() {
            moved.clear();
            for q in &r.points {
                let (Some(x), Some(y)) = (q.x.checked_add(off.x), q.y.checked_add(off.y)) else {
                    break;
                };
                moved.push(Point::new(x, y));
            }
            if moved.len() == r.points.len() && self.polygon(&moved) == Control::Stop {
                return Control::Stop;
            }
        }
        Control::Continue
    }

    /// The polygons looked at.
    pub fn polygons(&self) -> u64 {
        self.polygons
    }

    /// Whether the search stopped at [`SNAP_POLYGONS`] with more to look at.
    pub fn truncated(&self) -> bool {
        self.truncated
    }

    /// The nearest vertex within the radius, else the nearest point of an edge within it, else
    /// the point's own database unit.
    pub fn result(&self) -> Snapped {
        let (at, kind) = match (self.vertex, self.edge) {
            (Some((_, at)), _) => (at, SnapKind::Vertex),
            (None, Some((_, at))) => (at, SnapKind::Edge),
            (None, None) => (self.pointer, SnapKind::Dbu),
        };
        Snapped { at, kind }
    }
}

/// The query a snap reads: the layers' shapes in the square of the radius round the point,
/// rounded out to whole database units, exact and with no level of detail, so the snap is to the
/// shapes as they are.
pub fn snap_query(s: &Snap) -> Query {
    let r = if s.radius.is_finite() && s.radius > 0.0 {
        s.radius.ceil().min(i64::MAX as f64) as i64
    } else {
        0
    };
    let p = s.at;
    Query {
        top: s.top,
        transform: Transform::IDENTITY,
        region: Some(Rect {
            min: Point::new(p.x.saturating_sub(r), p.y.saturating_sub(r)),
            max: Point::new(p.x.saturating_add(r), p.y.saturating_add(r)),
        }),
        layers: s.layers.clone(),
        depth: s.depth,
        min_feature: 0,
        form: ResultForm::Flat,
        texts: false,
    }
}

/// Where `s.at` snaps to, and whether the search stopped at [`SNAP_POLYGONS`], over any source of
/// queries: `query` answers [`snap_query`] into a sink, as [`Index::query_with`] does or a
/// viewer's preview does. A repeated shape is looked at copy by copy.
pub fn snap_with(
    s: &Snap,
    query: &mut dyn FnMut(&Query, &mut dyn QuerySink) -> Result<QueryStats, IndexError>,
) -> Result<(Snapped, bool), IndexError> {
    let mut finder = SnapFinder::new(s.at, s.radius);
    query(&snap_query(s), &mut |e: QueryEvent| match &e {
        QueryEvent::Shapes(b) => finder.batch(b),
        QueryEvent::Repeated(r) => finder.repeated(r),
        _ => Control::Continue,
    })?;
    Ok((finder.result(), finder.truncated()))
}
