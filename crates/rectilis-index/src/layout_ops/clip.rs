// SPDX-License-Identifier: MIT OR Apache-2.0
//! The part of a layout inside a box, written as GDSII or OASIS.
//!
//! The top cell's own shapes are cut at the box. Each instance of the top is classified per
//! repetition: copies whose whole extent lies inside the box are kept as instances (a grid's
//! inside sub-rectangle stays one grid reference), their cells copied unchanged; the copies that
//! cross the box edge are flattened with a region query, cut and written into the top. Only the
//! crossing ring of an array is enumerated; a skewed lattice is kept as one line reference per
//! row. Properties carry over on every copied cell; the top's own elements, cut or flattened from
//! queries, lose theirs, as do a cell's and the file's in GDSII, and the file's standard ones
//! (`S_`), which describe the whole input; each is counted in [`ClipStats::dropped_properties`].
//! For now that count takes every property of the top's own elements, written or not, and none of
//! the elements of the children it flattens. Not carried over: text orientation and presentation,
//! GDSII NODE elements and the original form of paths (the index stores outlines). Instances of
//! cells the file never defines are dropped from the top, and a copied cell keeps its references
//! to them as written.
use std::collections::BTreeSet;
use std::ops::Range;

use rectilis_geom::{Point, Polygon, Rect, Transform, clip_polygon_to_rect};

use super::OpError;
use super::copy::copy_cells;
use super::writer::{OutputWriter, write_err};
use crate::error::IndexError;
use crate::model::{CellId, Control, Geometry, InstanceRef, Placement, Rep, Shape, TextItem};
use crate::query::{
    GridRange, InstanceHit, LayerFilter, Query, QueryEvent, QueryOptions, ResultForm, ShapeBatch,
    grid_index_range, offsets_in,
};
use crate::reader::Index;

/// The hierarchy depth a flattening query may descend to (the engine clamps it further).
const FLATTEN_DEPTH: u32 = 1_024;

/// Stands for "no bound" in the index arithmetic below; far from `i128` overflow.
const UNBOUNDED: i128 = 1 << 100;

/// What [`clip_into`] wrote.
#[derive(Clone, Copy, Debug, Default)]
pub struct ClipStats {
    /// Cells written, the top among them.
    pub cells: u64,
    /// Shapes written: the top's cuts and the copied cells' shapes.
    pub shapes: u64,
    /// Texts written.
    pub texts: u64,
    /// Placements kept whole.
    pub instances: u64,
    /// Copies of a placement that crossed the box and were flattened into the top.
    pub flattened: u64,
    /// Cuts that left no area and were dropped.
    pub degenerate_cuts: u64,
    /// Properties the output could not carry; see [`OutputWriter::dropped_properties`].
    pub dropped_properties: u64,
}

/// Writes the clip of `top` over `bx` into `w`, keeping the layers `layers` allows, its flat
/// queries within the memory `budget`.
pub fn clip_into(
    idx: &Index,
    w: &mut OutputWriter,
    top: CellId,
    bx: Rect,
    layers: &LayerFilter,
    budget: u64,
) -> Result<ClipStats, OpError> {
    let top_name = idx.cell(top)?.name.to_string();
    w.file_properties(&idx.file_properties()?)
        .map_err(write_err)?;
    // The top's own elements are cut or flattened from queries, which carry no properties, so
    // only the cell's own reach the output.
    let top_props = idx.properties(top)?;
    w.dropped_properties += top_props
        .elements
        .iter()
        .map(|(_, l)| l.len() as u64)
        .sum::<u64>();
    w.begin_cell(&top_name, &top_props.cell)
        .map_err(write_err)?;
    let mut clipper = Clipper {
        idx,
        w,
        bx,
        layers: layers.clone(),
        whole: BTreeSet::new(),
        stats: ClipStats::default(),
        budget,
    };
    clipper.top(top)?;
    let Clipper {
        w,
        whole,
        mut stats,
        ..
    } = clipper;
    w.end_cell().map_err(write_err)?;
    stats.cells = 1;
    let copied = copy_cells(idx, w, whole, layers)?;
    stats.cells += copied.cells;
    stats.shapes += copied.shapes;
    stats.texts += copied.texts;
    stats.instances += copied.instances;
    stats.dropped_properties = w.dropped_properties;
    Ok(stats)
}

struct Clipper<'a> {
    idx: &'a Index,
    w: &'a mut OutputWriter,
    bx: Rect,
    layers: LayerFilter,
    /// Cells with an instance kept whole; they are copied after the top.
    whole: BTreeSet<CellId>,
    stats: ClipStats,
    /// The memory budget its flat queries run within.
    budget: u64,
}

/// `lo <= i * step <= hi` solved for `i`, as an inclusive range; `None` for no solution and
/// the widest range when `step` is 0 and the condition holds.
fn solve(step: i128, lo: i128, hi: i128) -> Option<(i128, i128)> {
    if step == 0 {
        return (lo <= 0 && 0 <= hi).then_some((-UNBOUNDED, UNBOUNDED));
    }
    let (step, lo, hi) = if step < 0 {
        (-step, -hi, -lo)
    } else {
        (step, lo, hi)
    };
    let first = -((-lo).div_euclid(step));
    let last = hi.div_euclid(step);
    (first <= last).then_some((first, last))
}

/// The indices `0..n` whose multiple of `step` lies in `[lo, hi]` on both axes.
fn index_span(step: Point, lo: (i128, i128), hi: (i128, i128), n: u64) -> Range<u64> {
    let (Some(x), Some(y)) = (
        solve(i128::from(step.x), lo.0, hi.0),
        solve(i128::from(step.y), lo.1, hi.1),
    ) else {
        return 0..0;
    };
    let first = x.0.max(y.0).max(0);
    let last = x.1.min(y.1).min(i128::from(n) - 1);
    if first > last {
        0..0
    } else {
        first as u64..last as u64 + 1
    }
}

/// A lattice of several rows and columns whose steps are not along the axes.
fn is_skewed(cols: u64, rows: u64, cs: Point, rs: Point) -> bool {
    cols > 1 && rows > 1 && !((cs.y == 0 && rs.x == 0) || (cs.x == 0 && rs.y == 0))
}

fn grid_offset(i: u64, j: u64, cs: Point, rs: Point) -> Option<Point> {
    let (i, j) = (i128::from(i), i128::from(j));
    let x = i * i128::from(cs.x) + j * i128::from(rs.x);
    let y = i * i128::from(cs.y) + j * i128::from(rs.y);
    Some(Point::new(i64::try_from(x).ok()?, i64::try_from(y).ok()?))
}

/// The allowed range of a repetition offset, per axis, for a copy to lie inside the box.
#[derive(Clone, Copy)]
struct Allowed {
    lo: (i128, i128),
    hi: (i128, i128),
}

impl Allowed {
    fn contains(&self, o: Point) -> bool {
        let (x, y) = (i128::from(o.x), i128::from(o.y));
        self.lo.0 <= x && x <= self.hi.0 && self.lo.1 <= y && y <= self.hi.1
    }

    /// The sub-rectangle of `range` (column and row indices) whose every copy is inside the box,
    /// or `None` when there is none. Exact for lines and for lattices along the axes; `None` for
    /// a skewed lattice (see [`is_skewed`]).
    fn inner_rect(
        &self,
        range: &GridRange,
        (cols, rows): (u64, u64),
        (cs, rs): (Point, Point),
    ) -> Option<(Range<u64>, Range<u64>)> {
        let (lo, hi) = (self.lo, self.hi);
        let along_x = |step: i64, n| {
            index_span(
                Point::new(step, 0),
                (lo.0, -UNBOUNDED),
                (hi.0, UNBOUNDED),
                n,
            )
        };
        let along_y = |step: i64, n| {
            index_span(
                Point::new(0, step),
                (-UNBOUNDED, lo.1),
                (UNBOUNDED, hi.1),
                n,
            )
        };
        let (ci, rj) = if rows == 1 {
            (index_span(cs, lo, hi, cols), 0..1)
        } else if cols == 1 {
            (0..1, index_span(rs, lo, hi, rows))
        } else if cs.y == 0 && rs.x == 0 {
            (along_x(cs.x, cols), along_y(rs.y, rows))
        } else if cs.x == 0 && rs.y == 0 {
            (along_y(cs.y, cols), along_x(rs.x, rows))
        } else {
            // A skewed lattice has no inside rectangle; `Clipper::skewed` goes row by row.
            return None;
        };
        let clamp = |a: Range<u64>, b: &Range<u64>| a.start.max(b.start)..a.end.min(b.end);
        let (ci, rj) = (clamp(ci, &range.cols), clamp(rj, &range.rows));
        (ci.start < ci.end && rj.start < rj.end).then_some((ci, rj))
    }
}

/// How copies of a placement stand against a box.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Copies {
    /// Copies wholly inside the box: the offset of the first and, for more than one, the grid
    /// they make from it.
    Inside(Point, Option<Rep>),
    /// One copy that meets the box without lying inside it.
    Crossing(Point),
}

/// Sorts the copies of a placement against `bx`, handing `f` each run of copies inside and each
/// copy that crosses, in the order `rectilis clip` writes them. `b0` is the placed box of the
/// copy at offset 0 and `rep` the repetition; `orthogonal` says whether the placement is a right
/// angle without magnification, for a box moved otherwise is rounded and a copy is called inside
/// only one unit clear of the edge. Only the copies that meet the box are visited: a grid's inside
/// copies come as one sub-grid, and only the crossing ring is enumerated. On a skewed lattice a
/// copy of a cell with area that only touches the box is skipped, as it has nothing to cut, unless
/// `touching` says it counts; on a straight one it always counts.
pub(crate) fn classify(
    b0: &Rect,
    rep: Option<&Rep>,
    bx: &Rect,
    orthogonal: bool,
    touching: bool,
    overflow: &dyn Fn() -> OpError,
    f: &mut dyn FnMut(Copies) -> Result<(), OpError>,
) -> Result<(), OpError> {
    let m = i128::from(!orthogonal);
    let allowed = Allowed {
        lo: (
            i128::from(bx.min.x) - i128::from(b0.min.x) + m,
            i128::from(bx.min.y) - i128::from(b0.min.y) + m,
        ),
        hi: (
            i128::from(bx.max.x) - i128::from(b0.max.x) - m,
            i128::from(bx.max.y) - i128::from(b0.max.y) - m,
        ),
    };
    let crosses = |o: Point| b0.translate(o.x, o.y).is_some_and(|b| b.intersects(bx));
    let one_by_one = |f: &mut dyn FnMut(Copies) -> Result<(), OpError>| {
        for o in offsets_in(b0, rep, Some(bx)) {
            if allowed.contains(o) {
                f(Copies::Inside(o, None))?;
            } else if crosses(o) {
                f(Copies::Crossing(o))?;
            }
        }
        Ok(())
    };
    let Some(Rep::Grid {
        cols,
        rows,
        col_step,
        row_step,
    }) = rep
    else {
        return one_by_one(f);
    };
    let (cols, rows, cs, rs) = (*cols, *rows, *col_step, *row_step);
    let Some(range) = rep.and_then(|r| grid_index_range(b0, r, bx)) else {
        // No inverse for the lattice: test the copies one by one.
        return one_by_one(f);
    };
    if range.cols.is_empty() || range.rows.is_empty() {
        return Ok(());
    }
    if is_skewed(cols, rows, cs, rs) {
        return skewed(
            cols,
            &allowed,
            &range,
            (cs, rs),
            (b0, bx),
            touching,
            overflow,
            f,
        );
    }
    let inner = allowed.inner_rect(&range, (cols, rows), (cs, rs));
    let has_inner = inner.is_some();
    // Rows and columns of the inner rectangle; empty ranges at the start when none.
    let (inner_c, inner_r) = inner.unwrap_or((
        range.cols.start..range.cols.start,
        range.rows.start..range.rows.start,
    ));
    if has_inner {
        let first = grid_offset(inner_c.start, inner_r.start, cs, rs).ok_or_else(overflow)?;
        let (nc, nr) = (inner_c.end - inner_c.start, inner_r.end - inner_r.start);
        let rep = (nc > 1 || nr > 1).then_some(Rep::Grid {
            cols: nc,
            rows: nr,
            col_step: cs,
            row_step: rs,
        });
        f(Copies::Inside(first, rep))?;
    }
    // The crossing ring: every copy of the index range outside the inner rectangle.
    let mut visit = |i: u64, j: u64| -> Result<(), OpError> {
        let o = grid_offset(i, j, cs, rs).ok_or_else(overflow)?;
        if crosses(o) {
            f(Copies::Crossing(o))?;
        }
        Ok(())
    };
    let (rows_before, rows_after) = if has_inner {
        (range.rows.start..inner_r.start, inner_r.end..range.rows.end)
    } else {
        (range.rows.clone(), range.rows.end..range.rows.end)
    };
    for j in rows_before.chain(rows_after) {
        for i in range.cols.clone() {
            visit(i, j)?;
        }
    }
    if has_inner {
        let sides = (range.cols.start..inner_c.start).chain(inner_c.end..range.cols.end);
        if sides.clone().next().is_some() {
            for j in inner_r.clone() {
                for i in sides.clone() {
                    visit(i, j)?;
                }
            }
        }
    }
    Ok(())
}

/// A skewed lattice, row by row. In each row the copies inside the box are an interval of
/// columns and so are the copies that meet it (both sets are convex), so a row is solved, not
/// scanned: the inside interval is kept, consecutive rows with the same interval merging into one
/// grid reference, and only the meeting columns outside it (at most two runs) are crossing. A
/// copy that merely touches the box edge has nothing to cut and is skipped, unless the cell has no
/// area (a point or a line), where touching is all there can be, or `touching` says it counts.
#[allow(clippy::too_many_arguments)]
fn skewed(
    cols: u64,
    allowed: &Allowed,
    range: &GridRange,
    (cs, rs): (Point, Point),
    (b0, bx): (&Rect, &Rect),
    touching: bool,
    overflow: &dyn Fn() -> OpError,
    f: &mut dyn FnMut(Copies) -> Result<(), OpError>,
) -> Result<(), OpError> {
    // Offsets at which the placed box shares area with the box (or merely touches it).
    let strict = i128::from(b0.width() > 0 && b0.height() > 0 && !touching);
    let meet_lo = (
        i128::from(bx.min.x) - i128::from(b0.max.x) + strict,
        i128::from(bx.min.y) - i128::from(b0.max.y) + strict,
    );
    let meet_hi = (
        i128::from(bx.max.x) - i128::from(b0.min.x) - strict,
        i128::from(bx.max.y) - i128::from(b0.min.y) - strict,
    );
    let clamp = |r: Range<u64>| r.start.max(range.cols.start)..r.end.min(range.cols.end);
    // One grid reference for `count` consecutive rows from `first`, columns `interval`.
    let keep_rows = |(first, count, interval): (u64, u64, Range<u64>),
                     f: &mut dyn FnMut(Copies) -> Result<(), OpError>|
     -> Result<(), OpError> {
        let at = grid_offset(interval.start, first, cs, rs).ok_or_else(overflow)?;
        let k = interval.end - interval.start;
        let rep = (k > 1 || count > 1).then_some(Rep::Grid {
            cols: k,
            rows: count,
            col_step: cs,
            row_step: rs,
        });
        f(Copies::Inside(at, rep))
    };
    // The open group of rows: its first row, row count and column interval.
    let mut group: Option<(u64, u64, Range<u64>)> = None;
    for j in range.rows.clone() {
        let (sx, sy) = (
            i128::from(j) * i128::from(rs.x),
            i128::from(j) * i128::from(rs.y),
        );
        let shift = |v: (i128, i128)| (v.0 - sx, v.1 - sy);
        let meet = clamp(index_span(cs, shift(meet_lo), shift(meet_hi), cols));
        let inside = clamp(index_span(cs, shift(allowed.lo), shift(allowed.hi), cols));
        let inside = if inside.start < inside.end {
            inside
        } else {
            meet.start..meet.start
        };
        match &mut group {
            Some((_, count, interval)) if *interval == inside && !inside.is_empty() => {
                *count += 1;
            }
            _ => {
                if let Some(done) = group.take() {
                    keep_rows(done, f)?;
                }
                if !inside.is_empty() {
                    group = Some((j, 1, inside.clone()));
                }
            }
        }
        for run in [meet.start..inside.start, inside.end..meet.end] {
            if meet.is_empty() {
                break;
            }
            for i in run {
                let o = grid_offset(i, j, cs, rs).ok_or_else(overflow)?;
                f(Copies::Crossing(o))?;
            }
        }
    }
    if let Some(done) = group.take() {
        keep_rows(done, f)?;
    }
    Ok(())
}

impl Clipper<'_> {
    fn options(&self) -> QueryOptions {
        QueryOptions {
            max_depth: FLATTEN_DEPTH,
            ..QueryOptions::within(self.budget)
        }
    }

    /// The top's own geometry and texts, and its instances.
    fn top(&mut self, top: CellId) -> Result<(), OpError> {
        let idx = self.idx;
        let q = Query {
            top,
            transform: Transform::IDENTITY,
            region: Some(self.bx),
            layers: self.layers.clone(),
            depth: u32::MAX,
            min_feature: 0,
            form: ResultForm::Hierarchical,
            texts: true,
        };
        let mut failure: Option<OpError> = None;
        idx.query(&q, &self.options(), &mut |e| {
            let r = match e {
                QueryEvent::Instances(hits) => hits.iter().try_for_each(|h| self.instance(h)),
                other => self.cut_event(other),
            };
            match r {
                Ok(()) => Control::Continue,
                Err(e) => {
                    failure = Some(e);
                    Control::Stop
                }
            }
        })?;
        failure.map_or(Ok(()), Err)
    }

    fn cut_event(&mut self, e: QueryEvent) -> Result<(), OpError> {
        match e {
            QueryEvent::Shapes(batch) => self.cut_batch(&batch),
            // Not asked for (`keep_repetitions` is 0); cut as the polygons it stands for.
            QueryEvent::Repeated(r) => self.cut_batch(&r.to_batch()),
            QueryEvent::Texts(texts) => {
                for t in texts {
                    if self.bx.contains(t.at) {
                        self.stats.texts += 1;
                        self.w
                            .text(
                                &TextItem {
                                    properties: None,
                                    key: t.key,
                                    string: t.string,
                                    at: t.at,
                                    rep: None,
                                },
                                &[],
                            )
                            .map_err(write_err)?;
                    }
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn cut_batch(&mut self, batch: &ShapeBatch) -> Result<(), OpError> {
        for k in 0..batch.starts.len().saturating_sub(1) {
            let points = &batch.points[batch.starts[k] as usize..batch.starts[k + 1] as usize];
            let cut = cut(points, &self.bx);
            if cut.is_none() {
                self.stats.degenerate_cuts += 1;
            }
            if let Some(geometry) = cut {
                self.stats.shapes += 1;
                self.w
                    .shape(
                        &Shape {
                            properties: None,
                            key: batch.key,
                            geometry,
                            rep: None,
                        },
                        &[],
                    )
                    .map_err(write_err)?;
            }
        }
        Ok(())
    }

    /// Classifies every copy of one instance of the top against the box.
    fn instance(&mut self, hit: &InstanceHit) -> Result<(), OpError> {
        let idx = self.idx;
        let child = idx.cell(hit.cell)?;
        // A ghost has nothing to write, and a cell with no geometry nothing to cut.
        let Some(cell_box) = child.bbox.filter(|_| !child.ghost) else {
            return Ok(());
        };
        let overflow = || -> OpError {
            IndexError::CoordinateOverflow {
                cell: child.name.to_string(),
            }
            .into()
        };
        // The top is queried with the identity transform, so a repetition offset moves the
        // placed box by exactly that offset.
        let t0 = hit.placement.transform(Point::new(0, 0));
        let b0 = t0.apply_rect(&cell_box).ok_or_else(overflow)?;
        let (cell, placement) = (hit.cell, hit.placement);
        let bx = self.bx;
        classify(
            &b0,
            hit.rep.as_ref(),
            &bx,
            t0.is_orthogonal(),
            false,
            &overflow,
            &mut |copies| match copies {
                Copies::Inside(o, rep) => self.keep(cell, placement, o, rep),
                Copies::Crossing(o) => self.flatten(cell, &placement, o),
            },
        )
    }

    /// Writes `placement` moved by `off` (and repeated as `rep`) into the top and marks its cell
    /// to be copied whole.
    fn keep(
        &mut self,
        child: CellId,
        placement: Placement,
        off: Point,
        rep: Option<Rep>,
    ) -> Result<(), OpError> {
        let name = self.idx.cell(child)?.name.to_string();
        let add = |a: i64, b: i64| {
            a.checked_add(b)
                .ok_or_else(|| OpError::from(IndexError::CoordinateOverflow { cell: name.clone() }))
        };
        let moved = Placement {
            at: Point::new(add(placement.at.x, off.x)?, add(placement.at.y, off.y)?),
            ..placement
        };
        self.whole.insert(child);
        self.stats.instances += 1;
        self.w
            .instance(
                &InstanceRef {
                    properties: None,
                    child: name.clone(),
                    placement: moved,
                    rep,
                },
                &[],
            )
            .map_err(write_err)
    }

    /// Flattens one copy of `child` over the box, cutting its shapes, into the open top cell.
    fn flatten(&mut self, child: CellId, placement: &Placement, off: Point) -> Result<(), OpError> {
        let idx = self.idx;
        let mut q = Query::flat(child);
        q.transform = placement.transform(off);
        q.region = Some(self.bx);
        q.layers = self.layers.clone();
        self.stats.flattened += 1;
        let mut failure: Option<OpError> = None;
        idx.query(&q, &self.options(), &mut |e| match self.cut_event(e) {
            Ok(()) => Control::Continue,
            Err(e) => {
                failure = Some(e);
                Control::Stop
            }
        })?;
        failure.map_or(Ok(()), Err)
    }
}

/// The part of the polygon inside the box, or `None` when it has no area there. A result that is
/// an axis-aligned rectangle is returned as one.
pub(crate) fn cut(points: &[Point], bx: &Rect) -> Option<Geometry> {
    let polygon = Polygon {
        points: points.to_vec(),
    };
    if let Some(r) = polygon.as_axis_aligned_rect() {
        let i = r.intersection(bx)?;
        return (i.width() > 0 && i.height() > 0).then_some(Geometry::Rect(i));
    }
    let clipped = Polygon {
        points: clip_polygon_to_rect(points, bx)?,
    };
    Some(match clipped.as_axis_aligned_rect() {
        Some(r) => Geometry::Rect(r),
        None => Geometry::Polygon(clipped.points),
    })
}
