// SPDX-License-Identifier: MIT OR Apache-2.0
//! Queries over a persisted index: region, layers, depth, level of detail and result form, with
//! results streamed to a callback in batches.
//!
//! A flat query walks the hierarchy from the top cell with the top's transform. In each visited
//! cell the region is brought into cell coordinates (widened by a few units for rounding) and only
//! what it can touch is read: the tiles of a tiled cell whose loose bounds meet it, the instance
//! blocks whose R-tree leaves meet it, and, for a repetition, only the index range of copies that
//! meet it (see [`grid_index_range`]). Every shape that survives is transformed, rounded as the
//! flattener rounds, and tested against the region again in output coordinates, so culling in cell
//! coordinates can only be conservative. Cells too small for the requested detail are summarised
//! instead of descended into: a whole array below the level of detail is one [`CellBox`], and
//! shapes below it are added to a [`Density`].
//!
//! With [`QueryOptions::with_lod`] the level of detail also works above the single instance, from
//! what the index stores about groups of them: an R-tree node a few pixels across is one
//! [`CellBox`] (with `area` set) without its blocks being inflated, a child under a couple of
//! pixels is a [`CellBox`] without being descended into, and a tile a couple of pixels across
//! becomes [`Density`] values without its shapes being decoded. A tile with coverage cells that
//! small is drawn from its stored coverage grid, delivered as a [`CoverageGrid`] (as [`Density`]
//! values, one per covered cell, only under a placement that is not square to the axes). Between
//! that and what is worth reading shape by shape there are two more levels, both reported as
//! [`CoverageGrid`]s: a tile part with fine grids whose cells are a couple of pixels or less
//! is drawn from them, and a child cell that is a few pixels to a few dozen across is drawn from
//! a raster of the cell (`cellraster`), built once by a query of the cell on its own and shared by
//! every placement of it. All of it is off unless `min_feature` is set and the thresholds are
//! non-zero, and then a query returns what it always did.
//!
//! The index is untrusted. Every id, range and count is checked by the reader before this module
//! sees it, and what is left (an R-tree leaf past the leaf blocks, a hierarchy that loops) is
//! `Corrupt` or `CycleDetected`, never a panic or an unbounded walk.
use std::cell::Cell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Range;
use std::sync::Arc;

use rectilis_geom::{Point, Rect, Transform};
use rectilis_oasis::ReadOptions;
use zerocopy::little_endian::U64;

use crate::blocks::{BLOCK_SPLIT_RAW, DEFAULT_DECODE_BYTES, MAX_LONE_FOOTPRINT};
use crate::build::IndexOptions;
use crate::cellraster::{CellRaster, RASTER_MIN_SIDE, RASTER_SIDE, RasterBuilder, RasterCache};
use crate::coverage;
use crate::error::IndexError;
use crate::format::{
    CELL_GHOST, CELL_HAS_BBOX, CELL_TILED, COVERAGE_GRID, CellRecord, FINE_GRID, NodeSummaryRecord,
    TileRecord, TileSummaryRecord,
};
use crate::iblocks::decoded_size;
use crate::model::{
    CancelFlag, CellId, Control, Instance, InstanceRef, LayerKey, Placement, Rep, Shape, TextItem,
    rep_bbox,
};
use crate::pick::{PathStep, RepCopy};
use crate::qcache::{Ident, QueryCache};
use crate::reader::Index;
use crate::rtree::{self, Step};
use crate::source::{CellName, Source, SourceEvent};
use crate::tiles::{
    TileEntry, TileKey, decode_tile, decode_tile_within, loose_tile_bounds, tiles_touching,
};

type Res<T> = Result<T, IndexError>;

/// Things a unit test does at a chosen point of a walk, where a thread of its own could not land
/// reliably.
#[cfg(test)]
pub(crate) mod hooks {
    use std::cell::RefCell;

    type Hook = Box<dyn Fn()>;

    thread_local! {
        pub(crate) static RASTER_BUILD: RefCell<Option<Hook>> = const { RefCell::new(None) };
    }

    pub(super) fn before_raster_build() {
        RASTER_BUILD.with(|h| {
            if let Some(f) = h.borrow().as_ref() {
                f();
            }
        });
    }
}

/// A cell with fewer shape and instance records than this is descended into rather than rastered.
const RASTER_MIN_RECORDS: u64 = 8;

/// The walk recurses once per level; `QueryOptions::max_depth` is clamped to this so a large
/// value cannot exhaust the native stack of a 2 MiB thread (what `std::thread::spawn` and the test
/// harness give) in any mode, a raster build included (it takes whatever depth the outer walk has
/// left, so one walk is never deeper than this). Worked out from the stack each mode needed at
/// two depths (aarch64, every feature on), the deepest chain each mode survives on 2 MiB is, in
/// release / debug: level of detail off about 1,200 / 295, on with or without rasters 845 / 198
/// (a level of the walk costs about 2.4 KiB / 9.8 KiB of the level of detail's); this is three
/// quarters of the smaller of those. That holds only while the frames a level leaves on the
/// stack stay small: what is worked out only to decide whether to go down a level is kept out of
/// line (`descent`, `on_chain`, `block`, `boxed`, `rastered`), and with it inlined a level cost
/// 3.7 KiB in release and 630 levels overflowed 2 MiB. A caller with a bigger stack may not
/// raise it, so `max_depth` above it is `DepthExceeded` where the hierarchy is deeper. The
/// default `max_depth` of 64 is far inside it.
pub const MAX_WALK_DEPTH: u32 = if cfg!(debug_assertions) { 140 } else { 630 };

/// What [`IndexError::BudgetExceeded`] names when a query passes [`QueryOptions::max_instances`].
pub(crate) const INSTANCES_TESTED: &str = "instances tested by a query";

#[derive(Clone, Debug)]
/// Which layers a query answers with.
pub enum LayerFilter {
    /// Every layer the region holds.
    All,
    /// Only these, in whatever order they are given.
    Only(Vec<LayerKey>),
}

impl LayerFilter {
    pub(crate) fn allows(&self, key: LayerKey) -> bool {
        match self {
            LayerFilter::All => true,
            LayerFilter::Only(keys) => keys.contains(&key),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// Whether an answer is in the top cell's coordinates or keeps the hierarchy.
pub enum ResultForm {
    /// Every shape in output coordinates, the hierarchy walked for the caller.
    Flat,
    /// The cells' own shapes with the placements that put them where they are.
    Hierarchical,
}

#[derive(Clone, Debug)]
/// What to read: where, how deep, which layers, and in what form.
pub struct Query {
    /// The cell to read, which is where the walk starts.
    pub top: CellId,
    /// Top cell coordinates to output coordinates.
    pub transform: Transform,
    /// In output coordinates.
    pub region: Option<Rect>,
    /// Which layers to answer with.
    pub layers: LayerFilter,
    /// 0 is the top's own shapes only.
    pub depth: u32,
    /// Output units; 0 is exact.
    pub min_feature: u64,
    /// Flat or hierarchical.
    pub form: ResultForm,
    /// Answer with text labels as well as shapes.
    pub texts: bool,
}

impl Query {
    /// Everything below `top`, exact, with texts.
    pub fn flat(top: CellId) -> Query {
        Query {
            top,
            transform: Transform::IDENTITY,
            region: None,
            layers: LayerFilter::All,
            depth: u32::MAX,
            min_feature: 0,
            form: ResultForm::Flat,
            texts: true,
        }
    }
}

#[derive(Clone, Copy, Debug)]
/// The limits and thresholds a query is held to, which a caller sets once and reuses.
pub struct QueryOptions {
    /// Hierarchy deeper than this is `DepthExceeded`; values over 1,024 (256 in a debug build, whose frames are larger) count as that.
    pub max_depth: u32,
    /// Offsets of repetitions tested, over the whole query.
    pub max_instances: u64,
    /// Polygons per [`ShapeBatch`], and items per other event.
    pub batch_shapes: usize,
    /// Decoded untiled cells kept for the length of a query. A cell being visited is decoded
    /// whole whatever this is, so it bounds what is kept, not the cell in hand.
    pub cell_cache_bytes: u64,
    /// The level of detail above the single instance, in pixels of [`Query::min_feature`] output
    /// units (all four are off when `min_feature` is 0). An R-tree node of a cell's instances
    /// whose box, in output coordinates, is at most this many pixels on its longest side and lies
    /// inside the region becomes one [`CellBox`] (with its `area` set) without its instance blocks
    /// being read or anything below it visited. 0 turns node summaries off.
    pub lod_node_px: u32,
    /// An instance whose child box is under this many pixels on its longest side is a
    /// [`CellBox`] instead of being descended into. 0 keeps the single pixel of `min_feature`.
    pub lod_instance_px: u32,
    /// A tile whose side is under this many pixels is summed into [`Density`] values from its
    /// stored summaries, and a tile whose coverage cells (a sixteenth of its side) are no bigger
    /// than this is drawn from its coverage grids as one [`CoverageGrid`] (neighbouring cells are
    /// pooled while the result stays this size; under a placement that is not a multiple of a right
    /// angle, one [`Density`] per covered cell instead), without its shapes being decoded. A tile
    /// part with fine grids (see `coverage::decode_fine`) whose cells are no bigger than this is
    /// drawn from them as [`CoverageGrid`]s, again without its shapes being decoded. 0 keeps the
    /// single pixel of `min_feature` for the first and turns the others off.
    pub lod_tile_px: u32,
    /// An instance whose child box is at least [`lod_instance_px`](Self::lod_instance_px) and
    /// under this many pixels on its longest side is drawn from a raster of the child cell (see
    /// [`CoverageGrid`]) instead of being descended into: the cell is queried once, at about one
    /// raster cell to `lod_instance_px` pixels of the placement (4 to 32 to a side), and every
    /// placement of it drawn at that size reuses the result. Applies to flat queries of
    /// the whole depth without texts, and to placements that are a multiple of a right angle
    /// apart. 0 turns it off.
    pub lod_raster_px: u32,
    /// Memory the cell rasters of a query may hold; past it they are all dropped and built again
    /// as they are needed, which changes how long a query takes and nothing it returns, except
    /// that a rebuilt raster spends the instance budget again, so a query near `max_instances`
    /// can be refused at one size and not at another. A raster found in a shared
    /// [`QueryCache`] skips the instance budget that building it would have spent in the same
    /// way, so a query near `max_instances` can pass or fail depending on what the cache holds.
    pub raster_cache_bytes: u64,
    /// Memory one decode may take: the inflated bytes of a tile part or instance block and then
    /// what its records decode to (a polygon's points, a repetition's offsets, a block's
    /// instances). Over it is `BudgetExceeded`, whatever the checksum says. A part or block the
    /// writer made takes at most 24 MiB (`blocks::MAX_RECORD_FOOTPRINT`; 8 MiB raw plus
    /// `blocks::MAX_RECORD_DECODED` for instances), so 32 MiB decodes any of them, except a tile
    /// part with one record alone in it that passes that, see [`lone_bytes`](Self::lone_bytes).
    pub block_bytes: u64,
    /// The most a tile part holding one record may take to decode when it passes `block_bytes`:
    /// a part says (in `TileRecord::footprint`) what it takes, and is decoded within that, but
    /// never within more than this, and the real size is charged as it is decoded. The CLI takes
    /// it from the index (`DecodeNeeds::max_part_footprint`).
    pub lone_bytes: u64,
    /// A shape repeated at least this many times (its repetition's whole count) is sent as one
    /// [`QueryEvent::Repeated`] with the offsets of its copies in the region, instead of a polygon
    /// for each copy; 0, the default, turns it off, and then nothing a query sends changes. The
    /// repeated shapes stand for exactly the polygons they replace: the same points, in the same
    /// order and in the same batches (a batch is cut where a repeated shape goes, and a repeated
    /// shape where a batch ends), and they count towards `batch_shapes` and the pending bytes as
    /// those polygons would, so a repeated shape has at most `batch_shapes` copies and its list
    /// of offsets is never bigger than the polygons it stands for. A grid's copies are charged to
    /// [`max_instances`](Self::max_instances) before any is sent.
    ///
    /// A shape is kept only where the copies can be moved exactly: under a transform that turns by
    /// a multiple of a right angle (mirrored or not), magnifies by a whole number and moves by
    /// whole units, with every coordinate of the repetition well inside `f64`'s whole numbers. Any
    /// other placement, and a shape summed into a [`Density`], is sent as before. A grid whose steps
    /// run along the axes (or a line of copies) keeps its index ranges; any other grid, and an
    /// explicit repetition, lists its offsets. Cell rasters (see [`lod_raster_px`](Self::lod_raster_px))
    /// are built with it off.
    pub keep_repetitions: u64,
    /// Memory for the instance blocks a walk holds at once, decoded: the blocks of the cells
    /// being walked, each instance released when it has been walked. A block that would pass it
    /// is `BudgetExceeded`.
    pub held_bytes: u64,
}

/// What [`QueryOptions::with_lod`] sets `lod_node_px` to.
pub const DEFAULT_LOD_NODE_PX: u32 = 8;
/// What [`QueryOptions::with_lod`] sets `lod_instance_px` to.
pub const DEFAULT_LOD_INSTANCE_PX: u32 = 2;
/// What [`QueryOptions::with_lod`] sets `lod_tile_px` to.
pub const DEFAULT_LOD_TILE_PX: u32 = 2;
/// What [`QueryOptions::with_lod`] sets `lod_raster_px` to.
pub const DEFAULT_LOD_RASTER_PX: u32 = 32;

impl Default for QueryOptions {
    /// The level of detail is off above the single instance (`lod_*` all 0), so a query with
    /// `min_feature` set summarises exactly what it always has; [`QueryOptions::with_lod`] turns
    /// the rest on.
    fn default() -> QueryOptions {
        QueryOptions {
            max_depth: 64,
            max_instances: 1 << 32,
            batch_shapes: 4_096,
            cell_cache_bytes: 64 << 20,
            lod_node_px: 0,
            lod_instance_px: 0,
            lod_tile_px: 0,
            lod_raster_px: 0,
            raster_cache_bytes: 16 << 20,
            block_bytes: DEFAULT_DECODE_BYTES,
            lone_bytes: MAX_LONE_FOOTPRINT,
            held_bytes: 2 * DEFAULT_DECODE_BYTES,
            keep_repetitions: 0,
        }
    }
}

impl QueryOptions {
    /// The defaults with the level of detail on above the single instance, at
    /// [`DEFAULT_LOD_NODE_PX`], [`DEFAULT_LOD_INSTANCE_PX`], [`DEFAULT_LOD_TILE_PX`] and
    /// [`DEFAULT_LOD_RASTER_PX`]: what a view of a layout bigger than its pixels wants.
    pub fn with_lod() -> QueryOptions {
        QueryOptions {
            lod_node_px: DEFAULT_LOD_NODE_PX,
            lod_instance_px: DEFAULT_LOD_INSTANCE_PX,
            lod_tile_px: DEFAULT_LOD_TILE_PX,
            lod_raster_px: DEFAULT_LOD_RASTER_PX,
            ..QueryOptions::default()
        }
    }
}

/// Polygons of one layer. Polygon `k` is `points[starts[k]..starts[k + 1]]`; a rectangle is its
/// four corners counter-clockwise from `min` (before the transform).
#[derive(Clone, Debug, PartialEq)]
pub struct ShapeBatch {
    /// Which layer every polygon in the batch is on.
    pub key: LayerKey,
    /// Where each polygon's points begin, with a last entry past the end.
    pub starts: Vec<u32>,
    /// Every polygon's vertices, one after another.
    pub points: Vec<Point>,
}

/// One polygon and the copies of it a repetition makes, sent instead of the copies when
/// [`QueryOptions::keep_repetitions`] asks for it. `points` is the copy at the repetition's own
/// offset (index `(0, 0)` of a grid), transformed like any polygon, and each copy is `points`
/// moved by one of [`offsets`](RepeatedShape::offsets), which are in output coordinates already.
/// Only the copies that meet the query's region are listed, in the order the expanded query sends
/// them, and together they are exactly the polygons it would have sent in their place.
#[derive(Clone, Debug, PartialEq)]
pub struct RepeatedShape {
    /// Which layer the polygon is on.
    pub key: LayerKey,
    /// The polygon at the repetition's own offset.
    pub points: Vec<Point>,
    /// Where its copies are.
    pub offsets: RepOffsets,
}

/// Where the copies of a [`RepeatedShape`] are, relative to its `points`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RepOffsets {
    /// The copy at index `(i, j)` is moved by `origin + i * col_step + j * row_step`, for every `i`
    /// in `cols` and `j` in `rows`, `j` changing fastest. The indices are the repetition's own and
    /// the steps are transformed. A query sends `origin` as `(0, 0)`.
    Grid {
        /// Which column indices are in the answer.
        cols: Range<u64>,
        /// Which row indices are.
        rows: Range<u64>,
        /// One step along the column axis, transformed.
        col_step: Point,
        /// One step along the row axis, transformed.
        row_step: Point,
        /// Where index `(0, 0)` sits, which a query sends as `(0, 0)`.
        origin: Point,
    },
    /// The copies' offsets, one by one.
    List(Vec<Point>),
}

impl RepeatedShape {
    /// How many copies there are, saturating.
    pub fn copies(&self) -> u64 {
        match &self.offsets {
            RepOffsets::Grid { cols, rows, .. } => (cols.end.saturating_sub(cols.start))
                .saturating_mul(rows.end.saturating_sub(rows.start)),
            RepOffsets::List(v) => v.len() as u64,
        }
    }

    /// The offsets of the copies in order. An offset that does not fit `i64` (only in an event
    /// made by hand; a query never sends one) is left out.
    pub fn offsets(&self) -> impl Iterator<Item = Point> + '_ {
        let (grid, list) = match &self.offsets {
            RepOffsets::Grid {
                cols,
                rows,
                col_step,
                row_step,
                origin,
            } => (
                Some((cols.clone(), rows.clone(), *col_step, *row_step, *origin)),
                None,
            ),
            RepOffsets::List(v) => (None, Some(v.iter().copied())),
        };
        let grid = grid.into_iter().flat_map(|(cols, rows, c, r, o)| {
            cols.flat_map(move |i| {
                rows.clone().filter_map(move |j| {
                    let (i, j) = (i128::from(i), i128::from(j));
                    let x = i128::from(o.x) + i * i128::from(c.x) + j * i128::from(r.x);
                    let y = i128::from(o.y) + i * i128::from(c.y) + j * i128::from(r.y);
                    Some(Point::new(i64::try_from(x).ok()?, i64::try_from(y).ok()?))
                })
            })
        });
        grid.chain(list.into_iter().flatten())
    }

    /// Calls `f` with the points of each copy, in order. A copy with a point outside `i64` is left
    /// out.
    pub fn for_each_copy(&self, mut f: impl FnMut(&[Point])) {
        let mut buf = Vec::with_capacity(self.points.len());
        for off in self.offsets() {
            buf.clear();
            for p in &self.points {
                let (Some(x), Some(y)) = (p.x.checked_add(off.x), p.y.checked_add(off.y)) else {
                    break;
                };
                buf.push(Point::new(x, y));
            }
            if buf.len() == self.points.len() {
                f(&buf);
            }
        }
    }

    /// The copies as one batch of polygons, as the expanded query would have sent them. It holds
    /// every copy: a query's repeated shape has at most a batch's worth (`batch_shapes`) and is
    /// bounded like one; an event made by hand may be bigger.
    pub fn to_batch(&self) -> ShapeBatch {
        let mut b = ShapeBatch {
            key: self.key,
            starts: vec![0],
            points: Vec::new(),
        };
        self.for_each_copy(|pts| {
            b.points.extend_from_slice(pts);
            b.starts.push(b.points.len() as u32);
        });
        b
    }
}

#[derive(Clone, Debug, PartialEq)]
/// One text label the query found.
pub struct TextHit {
    /// Which layer and texttype it is on.
    pub key: LayerKey,
    /// The text itself.
    pub string: String,
    /// Where it sits, in output coordinates.
    pub at: Point,
}

/// Why a placement was reported as a box instead of being descended into. A depth cut is the
/// user's own choice and is drawn apart from a summary; the other three are the query's own
/// doing. Where more than one applies, the one earlier in this list wins: a depth cut opens on
/// the user's key, a cycle never opens, a detail cut opens on a zoom, and a preview's box may
/// fill in by itself. The reader is shown the reason that is still true after the others would
/// have been answered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cut {
    /// The placement is at the depth the query asked for ([`Query::depth`]).
    Depth,
    /// The cell places itself, directly or through a chain of placements, so descending would not
    /// end. Only a skeleton reports this; a built index has no cycle to walk.
    Cycle,
    /// The placement is below the level of detail: too small to draw at the pixel size asked for
    /// ([`Query::min_feature`] and the `lod_*` thresholds of [`QueryOptions`]).
    Detail,
    /// A preview holds no shapes for this cell: it has not read the cell yet, or it read it and
    /// the cache cannot keep what it found. Only a skeleton reports this. A later generation may
    /// replace the box with the cell's content and may not, and the emit site cannot tell which,
    /// which is why this does not promise that waiting answers it.
    Preview,
}

/// `count` copies of `cell` that were not descended into, within `bbox` (or, with `area` set,
/// the placements under a node of `cell`'s instances): those at the depth
/// limit or below the level of detail, counted exactly against the region (for a skewed lattice
/// with more than 2^20 index steps on both sides, an upper bound). A cell with no
/// geometry is also reported here at those boundaries, as a point box at its placement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CellBox {
    /// The cell the box stands for.
    pub cell: CellId,
    /// The box, in output coordinates.
    pub bbox: Rect,
    /// How many placements it stands for.
    pub count: u64,
    /// `None` for copies of `cell`. `Some` for the summary of an R-tree node of `cell`'s own
    /// instances (see [`QueryOptions::lod_node_px`]): `count` is then the placements below the
    /// node, of cells of every kind, and the value is the sum of the areas their boxes take in
    /// output units, which can exceed the box (placements overlap) or fall short of it.
    pub area: Option<u64>,
    /// The area of one copy of `cell` in output units: its own box, as `Rect::area` gives it. 0
    /// when the cell has no box, and 0 for a node summary (`area` is `Some`).
    pub child_area: u128,
    /// Why the placement was not descended into.
    pub cut: Cut,
}

/// Shapes of one layer below the level of detail. `count` follows the same rule as
/// [`CellBox::count`]: exact up to 2^20 outer steps of a skewed repetition, an upper bound beyond.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Density {
    /// Which layer.
    pub key: LayerKey,
    /// The box the shapes fit in, in output coordinates.
    pub bbox: Rect,
    /// How many shapes it stands for.
    pub count: u64,
    /// Their total area, in square output units, saturating.
    pub area: u64,
}

/// How a [`CoverageGrid`]'s cells lie in output coordinates against the grid they were stored in:
/// output cell `(ox, oy)` is stored cell `(sx, sy)` where, with `ox'` and `oy'` the indices
/// counted from the far side when `flip_x` and `flip_y` are set, `(sx, sy)` is `(ox', oy')` or,
/// with `swap`, `(oy', ox')`. Right-angle turns and mirrors of a stored grid are all of this form.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Orient {
    /// The stored grid's axes are exchanged.
    pub swap: bool,
    /// Its columns are counted from the far side.
    pub flip_x: bool,
    /// Its rows are counted from the far side.
    pub flip_y: bool,
}

impl Orient {
    /// The orientation a transform gives a grid; `None` unless it turns by a multiple of a right
    /// angle (at any magnification, mirrored or not).
    pub fn of(t: &Transform) -> Option<Orient> {
        let (x0, y0) = t.apply_f64(0.0, 0.0);
        let (ax, ay) = t.apply_f64(1.0, 0.0);
        let (bx, by) = t.apply_f64(0.0, 1.0);
        let (ex, ey, fx, fy) = (ax - x0, ay - y0, bx - x0, by - y0);
        let size = ex.abs() + ey.abs() + fx.abs() + fy.abs();
        if !size.is_finite() || size <= 0.0 {
            return None;
        }
        let tiny = size * 1e-9;
        let straight = ey.abs() <= tiny && fx.abs() <= tiny && ex.abs() > tiny && fy.abs() > tiny;
        let turned = ex.abs() <= tiny && fy.abs() <= tiny && ey.abs() > tiny && fx.abs() > tiny;
        if straight {
            Some(Orient {
                swap: false,
                flip_x: ex < 0.0,
                flip_y: fy < 0.0,
            })
        } else if turned {
            Some(Orient {
                swap: true,
                flip_x: fx < 0.0,
                flip_y: ey < 0.0,
            })
        } else {
            None
        }
    }
}

/// One layer's coverage in a [`CoverageGrid`]: `side * side` values, each the share of its cell
/// the layer covers as a fraction of `top` (measured by bounding box, so an upper bound for a
/// polygon, and 0 only where nothing is), stored as the grid's `orient` says. `key` is `None` for
/// the area taken by copies of cells that were not descended into, which carry no layer. `count`
/// is the number of shapes the whole layer of the grid stands for (placements, for `None`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GridLayer {
    /// Which layer, or `None` for the area of cells that were not descended into.
    pub key: Option<LayerKey>,
    /// One value per grid cell, in the stored orientation.
    pub cells: Box<[u8]>,
    /// The value a fully covered cell has.
    pub top: u8,
    /// How many shapes the layer of the grid stands for.
    pub count: u64,
}

/// How much of each cell of a square grid over `bbox` each of several layers covers: the level of
/// detail between a few pixels and a few cells. The layers of one tile part or one placement of a
/// cell share the box, the size and the orientation, and a placement shares its `layers` with
/// every other placement of the cell that is drawn at the same size. The grid is not cut to the
/// query's region (a consumer that draws into a window clips it).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CoverageGrid {
    /// The box the grid spans, in output coordinates.
    pub bbox: Rect,
    /// Cells along each side.
    pub side: u32,
    /// How the stored cells map onto that box.
    pub orient: Orient,
    /// One entry per layer, shared between placements drawn at the same size.
    pub layers: Arc<[GridLayer]>,
}

impl CoverageGrid {
    /// The memory the grid's layers take (a placement shares them with the others of its cell,
    /// but is charged all the same: it may be all that keeps them alive).
    pub fn bytes(&self) -> u64 {
        self.layers
            .iter()
            .map(|l| (l.cells.len() + size_of::<GridLayer>()) as u64)
            .sum::<u64>()
            + size_of::<CoverageGrid>() as u64
    }

    /// The value of output cell `(ox, oy)` of layer `layer`, counted from `bbox.min` along each
    /// axis; 0 outside the grid or for a layer that is not there.
    pub fn value(&self, layer: usize, ox: usize, oy: usize) -> u8 {
        let n = self.side as usize;
        let Some(l) = self.layers.get(layer) else {
            return 0;
        };
        if ox >= n || oy >= n {
            return 0;
        }
        let ox = if self.orient.flip_x { n - 1 - ox } else { ox };
        let oy = if self.orient.flip_y { n - 1 - oy } else { oy };
        let (sx, sy) = if self.orient.swap { (oy, ox) } else { (ox, oy) };
        l.cells.get(sy * n + sx).copied().unwrap_or(0)
    }

    /// The box of output cell `(ox, oy)`: `bbox` cut into `side` equal parts along each axis,
    /// rounded down.
    pub fn cell_rect(&self, ox: usize, oy: usize) -> Rect {
        let n = self.side.max(1) as i128;
        let edge = |lo: i64, hi: i64, i: usize| {
            (i128::from(lo) + (i128::from(hi) - i128::from(lo)) * i as i128 / n) as i64
        };
        Rect {
            min: Point::new(
                edge(self.bbox.min.x, self.bbox.max.x, ox),
                edge(self.bbox.min.y, self.bbox.max.y, oy),
            ),
            max: Point::new(
                edge(self.bbox.min.x, self.bbox.max.x, ox + 1),
                edge(self.bbox.min.y, self.bbox.max.y, oy + 1),
            ),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
/// One placement a hierarchical query found.
pub struct InstanceHit {
    /// The cell being placed.
    pub cell: CellId,
    /// The cell that places it.
    pub parent: CellId,
    /// The parent's own transform, from its coordinates to the output's.
    pub parent_transform: Transform,
    /// Where and how the child sits in the parent.
    pub placement: Placement,
    /// The repetition that copies it, if it has one.
    pub rep: Option<Rep>,
    /// The expanded box, in output coordinates.
    pub bbox: Rect,
}

/// A cell whose geometry had to be rounded to reach the output grid.
///
/// A placement's transform usually moves a database unit onto a database unit: a quarter turn, a
/// mirror and a whole-number translation all do, and so does a whole magnification. A turn that is
/// not a multiple of ninety degrees does not - forty-five degrees multiplies every coordinate by
/// the square root of two - so the geometry under it cannot be delivered exactly and is rounded to
/// the nearest unit, by up to half a unit on each coordinate.
///
/// The rounding is reported rather than hidden because the answer is then not exact, and a caller
/// measuring with it has to know. A caller drawing with it may not care, and ignores this. One
/// entry per cell however many times it is placed that way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rounded {
    /// The cell whose geometry had to be rounded.
    pub cell: CellId,
    /// Where it sits, in output coordinates - itself rounded, since it is a hint and not a
    /// measurement.
    pub at: Option<Rect>,
}

#[derive(Debug)]
/// One thing a query delivers to its sink.
pub enum QueryEvent {
    /// Polygons of one layer.
    Shapes(ShapeBatch),
    /// Text labels.
    Texts(Vec<TextHit>),
    /// Boxes standing for cells that were not descended into.
    CellBoxes(Vec<CellBox>),
    /// Shapes of one layer below the level of detail, as a count and an area.
    Densities(Vec<Density>),
    /// Grids of coverage below the level of detail: stored fine grids of tile parts and rasters of
    /// cells, only for a query with the level of detail on.
    Coverage(Vec<CoverageGrid>),
    /// Placements, for a hierarchical query.
    Instances(Vec<InstanceHit>),
    /// Cells whose geometry was rounded onto the output grid, so the answer is not exact. Every
    /// mode can produce these; a query whose placements are all orthogonal never does.
    Rounded(Vec<Rounded>),
    /// A shape and its copies, only for a query with [`QueryOptions::keep_repetitions`] set.
    Repeated(RepeatedShape),
}

/// Where a query's answers go. A closure taking a [`QueryEvent`] is one.
pub trait QuerySink {
    /// Takes one event, and says whether the query should go on.
    fn event(&mut self, e: QueryEvent) -> Control;
}

impl<F: FnMut(QueryEvent) -> Control> QuerySink for F {
    fn event(&mut self, e: QueryEvent) -> Control {
        self(e)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
/// What a query did: what it delivered, what it read, and whether it was cut short.
pub struct QueryStats {
    /// Polygons delivered in [`ShapeBatch`]es (copies of a [`RepeatedShape`] are counted apart).
    pub shapes: u64,
    /// [`RepeatedShape`]s delivered, and the copies they stand for.
    pub repeated: u64,
    /// Copies those repeated shapes stand for.
    pub repeated_copies: u64,
    /// Text labels delivered.
    pub texts: u64,
    /// Boxes delivered for cells that were not descended into.
    pub cell_boxes: u64,
    /// Density entries delivered.
    pub densities: u64,
    /// Copies of a child cell descended into.
    pub instances_visited: u64,
    /// Placements of cells the source never defined.
    pub ghost_instances: u64,
    /// Tile parts decoded.
    pub tiles_read: u64,
    /// Raw bytes of the tiles read.
    pub tile_bytes: u64,
    /// Cells read from the source because they were not tiled.
    pub source_cells_read: u64,
    /// Decodes answered from a cache instead.
    pub cache_hits: u64,
    /// Instance blocks inflated, ghost blocks included.
    pub blocks_inflated: u64,
    /// R-tree nodes summarised as one box without their blocks being read.
    pub nodes_summarised: u64,
    /// Instances turned into a box because their child was under the instance threshold.
    pub instances_summarised: u64,
    /// Cells whose geometry was rounded onto the output grid, counted once each. Non-zero means
    /// the answer is not exact.
    pub rounded_cells: u64,
    /// Tiles summed from their stored summaries.
    pub tiles_summarised: u64,
    /// Tile parts drawn from their coverage grids.
    pub tiles_from_coverage: u64,
    /// Tile parts drawn from their fine coverage grids.
    pub tiles_from_fine_coverage: u64,
    /// Placements of a cell drawn from its raster.
    pub instances_from_cell_raster: u64,
    /// Cell rasters built (a cell's again after the cache dropped it).
    pub cell_rasters_built: u64,
    /// [`CoverageGrid`]s delivered.
    pub coverage_grids: u64,
    /// Rasters and decoded cells found in the shared [`QueryCache`] instead of being built.
    pub shared_cache_hits: u64,
    /// The sink asked the query to stop, or a cancel ended it.
    pub stopped: bool,
    /// The query was ended by its [`CancelFlag`] (`stopped` is set too). What was delivered is
    /// a prefix of the full answer, and nothing the unfinished walk built was kept.
    pub cancelled: bool,
}

/// What a query may share with others, be ended by, and leave out: the options of
/// [`Index::query_with`].
#[derive(Clone, Copy, Default)]
pub struct QueryContext<'a> {
    /// Rasters and decoded cells kept between queries of one index.
    pub cache: Option<&'a QueryCache>,
    /// Ends the query when cancelled; see [`QueryStats::cancelled`].
    pub cancel: Option<&'a CancelFlag>,
    /// Cells left out: a placement of one, and everything below it, is not walked, so neither its
    /// shapes nor a summary of them come back (see [`HiddenCells`]).
    pub hidden: Option<&'a HiddenCells>,
    /// One copy of one placement, named by the chain of placements from the query's top down to
    /// it, and which side of it the query answers with: everything else (the context a view
    /// dims) or that copy alone (the cell a view looks into). See [`ViewPass`]. A chain whose
    /// first step's parent is not the top names nothing: around it is then everything, and
    /// inside it nothing.
    pub context: Option<(&'a [PathStep], Side)>,
}

/// Which side of the copy a [`QueryContext::context`] names a query answers with.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Side {
    /// Everything but that copy: the top's own shapes, every other placement, and the shapes of
    /// the cells on the way down.
    Around,
    /// That copy alone, with everything below it.
    Inside,
}

/// A set of cells a query leaves out ([`QueryContext::hidden`]), with what that does to the cells
/// above them.
///
/// A query that hides cells answers as a query of a file with every placement of a hidden cell
/// deleted would, at any level of detail: the level of detail stays on, so what it costs is what
/// the pixels need, not the placements under the hidden cell's ancestors. Four things carry
/// that, all worked out once here, bottom up by the stored depths, so a viewer's many tile
/// queries share them:
///
/// - A cell left with nothing to draw (no shape or text of its own, and every cell it places
///   hidden or left out the same way) is left out as a hidden cell is, so it is not boxed.
/// - A cell that places a left-out cell, or a cell whose box the set changed, has a box again:
///   its own shapes and texts and what is left below it ([`HiddenCells::visible_bbox`]). A copy
///   of it is boxed, culled and rastered by that box, so a box covers what is drawn and no more.
/// - Such a cell has its R-tree node summaries and node boxes again too, with the left-out
///   placements taken out and the rest boxed as they are left, counted as the build counts them;
///   the rest of its summaries are the stored ones.
/// - A cell's raster is the raster of what it draws with the set left out, kept in the shared
///   cache under the set ([`HiddenCells::raster_key`]) when the set reaches the cell, and under no
///   set when it does not, so a raster that does not change is shared with plain views.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HiddenCells {
    hidden: Vec<bool>,
    /// A hidden cell, or one with a hidden cell somewhere below it.
    reaches: Vec<bool>,
    /// A hidden cell, or one that draws nothing once the hidden cells are left out.
    out: Vec<bool>,
    cells: Vec<CellId>,
    /// Names the set in the shared cache; 0 for an empty set.
    key: u64,
    /// The box of what is left of each cell whose box the set changes; `None` for one left with
    /// nothing that has a box (cells with no geometry alone).
    boxes: HashMap<CellId, Option<Rect>>,
    /// The R-tree of each cell whose placements the set changes, as it is left.
    trees: HashMap<CellId, LeftTree>,
}

/// One cell's R-tree with a set of cells left out: per node, in node order, what it summarises and
/// its box (`None` for a node left with no placement).
#[derive(Clone, Debug, PartialEq, Eq)]
struct LeftTree {
    sums: Vec<NodeSummaryRecord>,
    rects: Vec<Option<Rect>>,
}

impl HiddenCells {
    /// The set of `cells` in `index`. Reads the instance blocks of every cell that places a cell
    /// left out or a cell whose box that changed, once, to take those placements out of its node
    /// summaries and boxes; where that leaves the cell a smaller box, its own shapes and texts are
    /// read once too.
    pub fn new(index: &Index, cells: &[CellId]) -> Result<HiddenCells, IndexError> {
        let n = index.cell_count() as usize;
        let mut hidden = vec![false; n];
        let mut list: Vec<CellId> = Vec::with_capacity(cells.len());
        for &c in cells {
            index.cell_record(c)?;
            if !std::mem::replace(&mut hidden[c.0 as usize], true) {
                list.push(c);
            }
        }
        list.sort_unstable_by_key(|c| c.0);
        let mut reaches = hidden.clone();
        let mut out = hidden.clone();
        let mut boxes = HashMap::new();
        let mut trees = HashMap::new();
        let mut key = 0;
        if !list.is_empty() {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            list.hash(&mut h);
            key = h.finish() | 1;
            let mut order: Vec<(u32, u32)> = Vec::with_capacity(n);
            for i in 0..n as u32 {
                order.push((index.cell(CellId(i))?.depth_below, i));
            }
            // Children are shallower than their parents, so each is settled before them.
            order.sort_unstable();
            let flag = |v: &[bool], c: CellId| v.get(c.0 as usize) == Some(&true);
            for (_, i) in order {
                let id = CellId(i);
                if hidden[i as usize] {
                    continue;
                }
                let kids = index.child_counts(id)?;
                if !kids.iter().any(|&(c, _)| flag(&reaches, c)) {
                    continue;
                }
                reaches[i as usize] = true;
                let rec = index.cell_record(id)?;
                let own = rec.shape_records.get() > 0 || rec.text_records.get() > 0;
                let mut blank = !own;
                for &(c, _) in &kids {
                    blank &= flag(&out, c) || index.cell(c)?.ghost;
                }
                if blank {
                    out[i as usize] = true;
                    continue;
                }
                if !kids
                    .iter()
                    .any(|&(c, _)| flag(&out, c) || boxes.contains_key(&c))
                {
                    continue;
                }
                let (below, tree) = placed_without(index, id, &out, &boxes)?;
                let stored = cell_bbox(rec);
                // What is left below can only shrink, and the cell's own shapes are inside its
                // stored box: when what is left still fills it, they need not be read.
                let left = if below == stored || !own {
                    below
                } else {
                    let mine = own_bbox(index, id)?;
                    match (mine, below) {
                        (Some(a), Some(b)) => Some(a.union(&b)),
                        (a, b) => a.or(b),
                    }
                };
                if left != stored {
                    boxes.insert(id, left);
                }
                if let Some(t) = tree {
                    trees.insert(id, t);
                }
            }
        }
        Ok(HiddenCells {
            hidden,
            reaches,
            out,
            cells: list,
            key,
            boxes,
            trees,
        })
    }

    /// The set of the cells named, each found by name; an unknown name is `UnknownCell`.
    pub fn of_names(index: &Index, names: &[String]) -> Result<HiddenCells, IndexError> {
        let mut cells = Vec::with_capacity(names.len());
        for name in names {
            cells.push(
                index
                    .cell_by_name(name)
                    .ok_or_else(|| IndexError::UnknownCell(name.clone()))?,
            );
        }
        HiddenCells::new(index, &cells)
    }

    /// Whether `id` is hidden.
    pub fn is_hidden(&self, id: CellId) -> bool {
        self.hidden.get(id.0 as usize) == Some(&true)
    }

    /// Whether `id` is hidden or places a hidden cell at some depth.
    pub fn reaches(&self, id: CellId) -> bool {
        self.reaches.get(id.0 as usize) == Some(&true)
    }

    /// Whether a query leaves `id` out: it is hidden, or draws nothing without the hidden cells.
    pub fn leaves_out(&self, id: CellId) -> bool {
        self.out.get(id.0 as usize) == Some(&true)
    }

    /// The box of what `id` draws with the set left out, in its own coordinates: its own shapes
    /// and texts and what is left below it. `None` for a cell left out, and for one with no
    /// geometry; the stored box ([`CellInfo::bbox`](crate::reader::CellInfo::bbox)) for a cell
    /// the set does not change. This is the extent a view of `id` with these cells hidden is
    /// fitted to, and the box a query boxes a copy of `id` with.
    pub fn visible_bbox(&self, index: &Index, id: CellId) -> Result<Option<Rect>, IndexError> {
        let rec = index.cell_record(id)?;
        if self.leaves_out(id) {
            return Ok(None);
        }
        Ok(self.bbox_of(id, rec))
    }

    /// The box of what is left of `id`, when the set changes it from the stored one.
    pub(crate) fn changed_bbox(&self, id: CellId) -> Option<Option<Rect>> {
        self.boxes.get(&id).copied()
    }

    /// [`visible_bbox`](Self::visible_bbox) of a cell not left out, given its record.
    fn bbox_of(&self, id: CellId, rec: &CellRecord) -> Option<Rect> {
        match self.boxes.get(&id) {
            Some(b) => *b,
            None => cell_bbox(rec),
        }
    }

    /// What the shared cache keeps the raster of `id` under: the set's own key when the set
    /// reaches `id` (its raster is then not the plain one), and 0, the key of no set, when it
    /// does not.
    pub fn raster_key(&self, id: CellId) -> u64 {
        if self.reaches(id) { self.key } else { 0 }
    }

    /// The node summaries and node boxes of `id` with the set left out, when the set changes them.
    fn tree(&self, id: CellId) -> Option<&LeftTree> {
        self.trees.get(&id)
    }

    /// The hidden cells, by id.
    pub fn cells(&self) -> &[CellId] {
        &self.cells
    }

    /// Whether nothing is hidden.
    pub fn is_empty(&self) -> bool {
        self.cells.is_empty()
    }
}

/// The box of `id`'s own shapes and texts, as the build boxes them (a repetition's every copy); its
/// placements are not read.
fn own_bbox(index: &Index, id: CellId) -> Result<Option<Rect>, IndexError> {
    let mut b: Option<Rect> = None;
    let mut overflow = false;
    index.cell_content_stream(id, &mut |item| {
        let r = match item {
            CellItem::Shape(s) => rep_bbox(&s.geometry.bbox(), s.rep.as_ref()),
            CellItem::Text(t) => rep_bbox(
                &Rect {
                    min: t.at,
                    max: t.at,
                },
                t.rep.as_ref(),
            ),
            // Placements follow the shapes and texts.
            CellItem::Instance(_) => return Control::Stop,
        };
        match r {
            Some(r) => {
                b = Some(b.map_or(r, |x| x.union(&r)));
                Control::Continue
            }
            None => {
                overflow = true;
                Control::Stop
            }
        }
    })?;
    if overflow {
        return Err(IndexError::CoordinateOverflow {
            cell: index.cell(id)?.name.to_string(),
        });
    }
    Ok(b)
}

/// What is left of `id`'s placements with the cells `out` marks taken out and every other placed
/// at its box in `boxes` (the stored box for a cell not in it): the box of what they draw, and,
/// for a cell with node summaries, its R-tree again with each placement taken out counted out of
/// its leaf's summary as the build counts one in (its copies, and one copy's box area times
/// them), each placement whose box shrank counted with its new area, each leaf's box made from
/// the placements it still holds, and all of it summed and joined up the tree. The pieces of an
/// explicit repetition the build cut up give every leaf they are in the box of the whole
/// repetition, as the build places them, so that the tree is the one a file without the left-out
/// cells would have.
fn placed_without(
    index: &Index,
    id: CellId,
    out: &[bool],
    boxes: &HashMap<CellId, Option<Rect>>,
) -> Result<(Option<Rect>, Option<LeftTree>), IndexError> {
    let stored = index.node_summaries(id)?;
    let nodes = index.instance_tree(id)?;
    let rec = index.cell_record(id)?;
    let leaves = rec
        .block_count
        .get()
        .saturating_sub(rec.ghost_block_count.get());
    let budget = QueryOptions::default().block_bytes;
    let union = |a: Option<Rect>, b: Rect| Some(a.map_or(b, |a| a.union(&b)));
    let mut extent: Option<Rect> = None;
    let mut leaf_sums = Vec::with_capacity(stored.len().min(leaves as usize));
    let mut leaf_rects: Vec<Option<Rect>> = vec![None; leaves as usize];
    // The repetition the instances read last belong to: its child, the hull of its pieces so far
    // and the leaves they are in, from the first to the last.
    let mut group: Option<(CellId, Rect, usize, usize)> = None;
    let close = |group: Option<(CellId, Rect, usize, usize)>, rects: &mut [Option<Rect>]| {
        if let Some((_, hull, from, to)) = group
            && to > from
        {
            for r in &mut rects[from..=to] {
                *r = union(*r, hull);
            }
        }
    };
    for k in 0..leaves {
        let (mut placements, mut area) = match stored.get(k as usize) {
            Some(s) => (s.placements.get(), s.area.get()),
            None if stored.is_empty() => (0, 0),
            None => {
                return Err(IndexError::Corrupt {
                    what: "node summaries outside their section",
                    offset: 0,
                });
            }
        };
        let slot = k as usize;
        let mut failure: Option<IndexError> = None;
        let mut each = |inst: &Instance| -> Result<(), IndexError> {
            let copies = inst.rep.as_ref().map_or(1, Rep::count);
            let at = inst.placement.transform(Point::new(0, 0));
            let one = |b: Option<Rect>| {
                let a = b.and_then(|b| at.apply_rect(&b)).map_or(0, |b| b.area());
                u64::try_from(a.saturating_mul(u128::from(copies))).unwrap_or(u64::MAX)
            };
            let was = cell_bbox(index.cell_record(inst.child)?);
            if out.get(inst.child.0 as usize) == Some(&true) {
                placements = placements.saturating_sub(copies);
                area = area.saturating_sub(one(was));
                return Ok(());
            }
            let now = boxes.get(&inst.child).copied().unwrap_or(was);
            if now != was {
                area = area.saturating_sub(one(was).saturating_sub(one(now)));
            }
            let base = match now {
                Some(b) => at.apply_rect(&b),
                None => Some(Rect {
                    min: inst.placement.at,
                    max: inst.placement.at,
                }),
            };
            let exp = base
                .and_then(|b| rep_bbox(&b, inst.rep.as_ref()))
                .ok_or_else(|| IndexError::CoordinateOverflow {
                    cell: index
                        .cell(id)
                        .map_or_else(|_| String::new(), |c| c.name.to_string()),
                })?;
            leaf_rects[slot] = union(leaf_rects[slot], exp);
            // A piece of the repetition before joins its hull; anything else starts another.
            match &mut group {
                Some((child, hull, _, to)) if inst.continues && *child == inst.child => {
                    *hull = hull.union(&exp);
                    *to = slot;
                }
                _ => close(
                    group.replace((inst.child, exp, slot, slot)),
                    &mut leaf_rects,
                ),
            }
            // A cell with no geometry is walked to as a point, but gives its parent no box.
            if now.is_some() {
                extent = union(extent, exp);
            }
            Ok(())
        };
        index.instance_block_within(id, k, budget, &mut |inst| match each(&inst) {
            Ok(()) => Control::Continue,
            Err(e) => {
                failure = Some(e);
                Control::Stop
            }
        })?;
        if let Some(e) = failure {
            return Err(e);
        }
        leaf_sums.push(NodeSummaryRecord {
            placements: U64::new(placements),
            area: U64::new(area),
        });
    }
    close(group, &mut leaf_rects);
    let tree = if stored.is_empty() {
        None
    } else {
        Some(LeftTree {
            sums: rtree::sum_up(nodes, &leaf_sums),
            rects: rtree::rects_up(nodes, &leaf_rects)?,
        })
    };
    Ok((extent, tree))
}

/// One query a view is drawn by: which side of the copy looked into it answers with, and whether
/// what it returns is the dimmed context or drawn in full ([`view_passes`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ViewPass {
    /// The side of the view's context the query answers with ([`QueryContext::context`]);
    /// `None` for a view that looks into nothing.
    pub side: Option<Side>,
    /// What this pass returns is the context, drawn dimmed; otherwise it is drawn in full.
    pub dimmed: bool,
}

impl ViewPass {
    /// The context the pass's query runs with, given the view's chain of placements.
    pub fn context<'a>(&self, path: &'a [PathStep]) -> Option<(&'a [PathStep], Side)> {
        self.side.map(|side| (path, side))
    }
}

/// The queries that draw a view looking into `context` (a chain of placements from the top
/// down, as `Index::context_path` finds one), each of the view's top with the caller's own
/// region, layers and level of detail: with no context, one pass in full; with one, first
/// [`Side::Around`] dimmed, then [`Side::Inside`] in full. Drawn in that order, the cell looked
/// into is over the dimmed rest, and nothing is drawn twice.
pub fn view_passes(context: &[PathStep]) -> Vec<ViewPass> {
    if context.is_empty() {
        return vec![ViewPass {
            side: None,
            dimmed: false,
        }];
    }
    vec![
        ViewPass {
            side: Some(Side::Around),
            dimmed: true,
        },
        ViewPass {
            side: Some(Side::Inside),
            dimmed: false,
        },
    ]
}

/// One cell as stored, handed out by [`Index::cell_content_stream`].
#[derive(Debug)]
pub enum CellItem<'a> {
    /// A shape of the cell.
    Shape(&'a Shape),
    /// A text label of it.
    Text(&'a TextItem),
    /// A cell it places.
    Instance(&'a InstanceRef),
}

// ---------------------------------------------------------------------------------------
// The index arithmetic of repetitions.
// ---------------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
/// A rectangle of repetition indices: which copies of a grid an answer covers.
pub struct GridRange {
    /// Which column indices.
    pub cols: Range<u64>,
    /// Which row indices.
    pub rows: Range<u64>,
}

fn floor_div(a: i128, b: i128) -> i128 {
    let (a, b) = if b < 0 { (-a, -b) } else { (a, b) };
    a.div_euclid(b)
}

fn ceil_div(a: i128, b: i128) -> i128 {
    let (a, b) = if b < 0 { (-a, -b) } else { (a, b) };
    -((-a).div_euclid(b))
}

/// The `i` with `lo <= i * step <= hi`, as an inclusive range; unbounded when `step` is 0 and
/// the condition holds for it, `None` when no `i` fits.
fn solve(step: i128, lo: i128, hi: i128) -> Option<(i128, i128)> {
    if step == 0 {
        return (lo <= 0 && 0 <= hi).then_some((i128::MIN, i128::MAX));
    }
    let (a, b) = if step > 0 {
        (ceil_div(lo, step), floor_div(hi, step))
    } else {
        (ceil_div(hi, step), floor_div(lo, step))
    };
    (a <= b).then_some((a, b))
}

fn clamp_index(range: Option<(i128, i128)>, n: u64) -> Range<u64> {
    let Some((lo, hi)) = range else { return 0..0 };
    let lo = lo.max(0);
    let hi = hi.min(i128::from(n) - 1);
    if lo > hi {
        0..0
    } else {
        lo as u64..hi as u64 + 1
    }
}

fn intersect(a: Option<(i128, i128)>, b: Option<(i128, i128)>) -> Option<(i128, i128)> {
    let (a, b) = (a?, b?);
    let (lo, hi) = (a.0.max(b.0), a.1.min(b.1));
    (lo <= hi).then_some((lo, hi))
}

/// The index rectangle of a grid whose copies can meet `region`: exact for steps along the axes
/// and for a single row or column, a few indices too wide for a general lattice.
fn index_range(
    base: &Rect,
    cols: u64,
    rows: u64,
    col_step: Point,
    row_step: Point,
    region: &Rect,
) -> Option<GridRange> {
    let empty = GridRange {
        cols: 0..0,
        rows: 0..0,
    };
    if cols == 0 || rows == 0 {
        return Some(empty);
    }
    // A copy at offset `o` meets the region exactly when `o` lies in this box.
    let lo_x = i128::from(region.min.x) - i128::from(base.max.x);
    let hi_x = i128::from(region.max.x) - i128::from(base.min.x);
    let lo_y = i128::from(region.min.y) - i128::from(base.max.y);
    let hi_y = i128::from(region.max.y) - i128::from(base.min.y);
    let (c, r) = (
        (i128::from(col_step.x), i128::from(col_step.y)),
        (i128::from(row_step.x), i128::from(row_step.y)),
    );
    let pair = |i: Option<(i128, i128)>, j: Option<(i128, i128)>| match (i, j) {
        (Some(_), Some(_)) => GridRange {
            cols: clamp_index(i, cols),
            rows: clamp_index(j, rows),
        },
        _ => GridRange {
            cols: 0..0,
            rows: 0..0,
        },
    };
    if c.1 == 0 && r.0 == 0 && c.0 != 0 && r.1 != 0 {
        return Some(pair(solve(c.0, lo_x, hi_x), solve(r.1, lo_y, hi_y)));
    }
    if c.0 == 0 && r.1 == 0 && c.1 != 0 && r.0 != 0 {
        return Some(pair(solve(c.1, lo_y, hi_y), solve(r.0, lo_x, hi_x)));
    }
    if rows == 1 {
        let i = intersect(solve(c.0, lo_x, hi_x), solve(c.1, lo_y, hi_y));
        return Some(GridRange {
            cols: clamp_index(i, cols),
            rows: if i.is_some() { 0..1 } else { 0..0 },
        });
    }
    if cols == 1 {
        let j = intersect(solve(r.0, lo_x, hi_x), solve(r.1, lo_y, hi_y));
        return Some(GridRange {
            cols: if j.is_some() { 0..1 } else { 0..0 },
            rows: clamp_index(j, rows),
        });
    }
    let det = c.0 * r.1 - c.1 * r.0;
    if det != 0 {
        // Invert the step matrix over the corners of the offset box: the image of a box under a
        // linear map is spanned by the images of its corners.
        let (cx, cy, rx, ry, d) = (c.0 as f64, c.1 as f64, r.0 as f64, r.1 as f64, det as f64);
        let mut lim = [
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::INFINITY,
            f64::NEG_INFINITY,
        ];
        for (qx, qy) in [(lo_x, lo_y), (hi_x, lo_y), (hi_x, hi_y), (lo_x, hi_y)] {
            let (qx, qy) = (qx as f64, qy as f64);
            let i = (ry * qx - rx * qy) / d;
            let j = (cx * qy - cy * qx) / d;
            lim[0] = lim[0].min(i);
            lim[1] = lim[1].max(i);
            lim[2] = lim[2].min(j);
            lim[3] = lim[3].max(j);
        }
        // One step of slack each way absorbs the rounding of the divisions.
        let span = |lo: f64, hi: f64, n: u64| -> Range<u64> {
            let lo = (lo.floor() - 2.0).max(0.0);
            let hi = (hi.ceil() + 2.0).min((n - 1) as f64);
            if lo > hi || !lo.is_finite() || !hi.is_finite() {
                0..0
            } else {
                lo as u64..(hi as u64).saturating_add(1).min(n)
            }
        };
        return Some(GridRange {
            cols: span(lim[0], lim[1], cols),
            rows: span(lim[2], lim[3], rows),
        });
    }
    None
}

/// For a grid, the smallest index rectangle holding every `(i, j)` whose copy of `base` meets
/// `region`: exact by division when the steps run along the axes or the grid is a single row or
/// column (a line, which is how OASIS line repetitions arrive), and by inverting the step matrix
/// in `f64` otherwise (a few indices too wide at worst, so callers still test each copy). `None`
/// for an explicit repetition, or for a grid of several rows and columns whose steps are
/// parallel or zero, which has no inverse.
pub fn grid_index_range(base: &Rect, rep: &Rep, region: &Rect) -> Option<GridRange> {
    match rep {
        Rep::Grid {
            cols,
            rows,
            col_step,
            row_step,
        } => index_range(base, *cols, *rows, *col_step, *row_step, region),
        Rep::Explicit(_) => None,
    }
}

enum Walk<'a> {
    Single(bool),
    Explicit(std::slice::Iter<'a, Point>),
    Grid {
        cols: Range<u64>,
        rows: Range<u64>,
        i: u64,
        j: u64,
        col_step: Point,
        row_step: Point,
    },
}

/// The offsets of a repetition that put `base` on `region`, found without visiting the copies a
/// grid's index range excludes. `tested` counts candidates, `exceeded` says `limit` stopped it.
pub(crate) struct Offsets<'a> {
    base: Rect,
    region: Option<Rect>,
    walk: Walk<'a>,
    pub(crate) tested: u64,
    limit: u64,
    pub(crate) exceeded: bool,
    cancel: Option<&'a CancelFlag>,
    /// The flag was up when checked: the iteration ended there, not at the last offset.
    pub(crate) cancelled: bool,
}

/// How many offsets are tested between looks at a [`CancelFlag`].
const CANCEL_EVERY: u64 = 4_096;

impl<'a> Offsets<'a> {
    pub(crate) fn new(
        base: &Rect,
        rep: Option<&'a Rep>,
        region: Option<&Rect>,
        limit: u64,
    ) -> Offsets<'a> {
        let walk = match rep {
            None => Walk::Single(false),
            Some(Rep::Explicit(offsets)) => Walk::Explicit(offsets.iter()),
            Some(Rep::Grid {
                cols,
                rows,
                col_step,
                row_step,
            }) => {
                let range = region
                    .and_then(|r| index_range(base, *cols, *rows, *col_step, *row_step, r))
                    .unwrap_or(GridRange {
                        cols: 0..*cols,
                        rows: 0..*rows,
                    });
                Walk::Grid {
                    i: range.cols.start,
                    j: range.rows.start,
                    cols: range.cols,
                    rows: range.rows,
                    col_step: *col_step,
                    row_step: *row_step,
                }
            }
        };
        Offsets {
            base: *base,
            region: region.copied(),
            walk,
            tested: 0,
            limit,
            exceeded: false,
            cancel: None,
            cancelled: false,
        }
    }

    /// Ends the iteration early, every `CANCEL_EVERY` offsets tested, when `flag` is cancelled.
    pub(crate) fn with_cancel(mut self, flag: Option<&'a CancelFlag>) -> Offsets<'a> {
        self.cancel = flag;
        self
    }

    fn meets(&self, ox: i128, oy: i128) -> bool {
        let Some(r) = &self.region else { return true };
        let b = &self.base;
        i128::from(b.min.x) + ox <= i128::from(r.max.x)
            && i128::from(b.max.x) + ox >= i128::from(r.min.x)
            && i128::from(b.min.y) + oy <= i128::from(r.max.y)
            && i128::from(b.max.y) + oy >= i128::from(r.min.y)
    }
}

impl Iterator for Offsets<'_> {
    type Item = Point;

    fn next(&mut self) -> Option<Point> {
        loop {
            let (ox, oy) = match &mut self.walk {
                Walk::Single(done) => {
                    if std::mem::replace(done, true) {
                        return None;
                    }
                    (0, 0)
                }
                Walk::Explicit(it) => {
                    let p = it.next()?;
                    (i128::from(p.x), i128::from(p.y))
                }
                Walk::Grid {
                    cols,
                    rows,
                    i,
                    j,
                    col_step,
                    row_step,
                } => {
                    if rows.is_empty() || *i >= cols.end {
                        return None;
                    }
                    let (ci, cj) = (i128::from(*i), i128::from(*j));
                    *j += 1;
                    if *j >= rows.end {
                        *j = rows.start;
                        *i += 1;
                    }
                    (
                        ci * i128::from(col_step.x) + cj * i128::from(row_step.x),
                        ci * i128::from(col_step.y) + cj * i128::from(row_step.y),
                    )
                }
            };
            if self.tested >= self.limit {
                self.exceeded = true;
                return None;
            }
            self.tested += 1;
            if self.tested.is_multiple_of(CANCEL_EVERY)
                && self.cancel.is_some_and(CancelFlag::is_cancelled)
            {
                self.cancelled = true;
                return None;
            }
            if let (Ok(x), Ok(y)) = (i64::try_from(ox), i64::try_from(oy))
                && self.meets(ox, oy)
            {
                return Some(Point::new(x, y));
            }
        }
    }
}

/// Every offset of `rep` (the single offset `(0, 0)` without one) at which `base` meets
/// `region`, or all of them without a region. A grid is not walked in full: only the index range
/// of [`grid_index_range`] (or, for a line of copies, the exact range along it) is visited.
pub fn offsets_in<'a>(
    base: &Rect,
    rep: Option<&'a Rep>,
    region: Option<&Rect>,
) -> impl Iterator<Item = Point> + use<'a> {
    Offsets::new(base, rep, region, u64::MAX)
}

/// The most candidates `count_offsets` solves one by one for a general lattice before it settles
/// for the size of the index rectangle.
const EXACT_COUNT_LOOP: u64 = 1 << 20;

/// How many offsets of `rep` put `base` on `region` (all of them without a region), saturating;
/// then the candidates tested, and whether `limit` on them was passed. Exact except for a general
/// lattice (not along the axes, several rows and columns) whose index rectangle is longer than
/// `EXACT_COUNT_LOOP` on both sides, where it is the size of that rectangle.
pub(crate) fn count_offsets(
    base: &Rect,
    rep: Option<&Rep>,
    region: Option<&Rect>,
    limit: u64,
) -> (u64, u64, bool) {
    let Some(region) = region else {
        return (rep.map_or(1, Rep::count), 0, false);
    };
    if let Some(Rep::Grid {
        cols,
        rows,
        col_step,
        row_step,
    }) = rep
        && let Some(range) = index_range(base, *cols, *rows, *col_step, *row_step, region)
    {
        let (nc, nr) = (
            range.cols.end - range.cols.start,
            range.rows.end - range.rows.start,
        );
        let (c, r) = (col_step, row_step);
        let exact = (c.y == 0 && r.x == 0 && c.x != 0 && r.y != 0)
            || (c.x == 0 && r.y == 0 && c.y != 0 && r.x != 0)
            || *rows == 1
            || *cols == 1;
        if exact || nc.min(nr) > EXACT_COUNT_LOOP {
            return (nc.saturating_mul(nr), 0, false);
        }
        // For each index along the shorter side, the other index is an interval.
        let along_cols = nc <= nr;
        let (outer, inner, inner_n) = if along_cols {
            (range.cols.clone(), (*row_step, *col_step), *rows)
        } else {
            (range.rows.clone(), (*col_step, *row_step), *cols)
        };
        let (lo_x, hi_x) = (
            i128::from(region.min.x) - i128::from(base.max.x),
            i128::from(region.max.x) - i128::from(base.min.x),
        );
        let (lo_y, hi_y) = (
            i128::from(region.min.y) - i128::from(base.max.y),
            i128::from(region.max.y) - i128::from(base.min.y),
        );
        // `inner.1` is the step of the outer index, `inner.0` the step of the one solved for.
        let (solved, fixed) = inner;
        let mut total = 0u64;
        let mut tested = 0u64;
        for k in outer {
            tested += 1;
            if tested > limit {
                return (total, tested, true);
            }
            let shift = i128::from(k);
            let ix = solve(
                i128::from(solved.x),
                lo_x - shift * i128::from(fixed.x),
                hi_x - shift * i128::from(fixed.x),
            );
            let iy = solve(
                i128::from(solved.y),
                lo_y - shift * i128::from(fixed.y),
                hi_y - shift * i128::from(fixed.y),
            );
            let span = clamp_index(intersect(ix, iy), inner_n);
            total = total.saturating_add(span.end - span.start);
        }
        return (total, tested, false);
    }
    let mut it = Offsets::new(base, rep, Some(region), limit);
    let n = it.by_ref().count() as u64;
    (n, it.tested, it.exceeded)
}

// ---------------------------------------------------------------------------------------
// Test hooks.
// ---------------------------------------------------------------------------------------

thread_local! {
    static TILES_LIVE: Cell<u32> = const { Cell::new(0) };
    static TILES_PEAK: Cell<u32> = const { Cell::new(0) };
}

/// The most tiles inflated at once on this thread since `tile_peak_reset`. Only for tests.
#[doc(hidden)]
pub fn tile_peak() -> u32 {
    TILES_PEAK.with(Cell::get)
}

#[doc(hidden)]
pub fn tile_peak_reset() {
    TILES_PEAK.with(|c| c.set(0));
}

/// String `id` of the index, owned, unless it is longer than `limit`: one that is would be copied
/// for every text that names it.
fn string_within(idx: &Index, id: u32, limit: u64) -> Res<String> {
    let s = idx.string(id)?;
    if s.len() as u64 > limit {
        return Err(IndexError::BudgetExceeded {
            what: "text string",
        });
    }
    Ok(s.to_string())
}

/// Polygons and texts a query holds for its next events, in bytes, before it sends them all. A
/// fixed number, not one taken from a budget: where events are cut must not depend on how much
/// memory a caller has, or the order of what different layers deliver would.
pub const PENDING_BYTES: u64 = 32 << 20;

/// The pieces of one explicit repetition that the build cut up (consecutive instances of one
/// child with one placement, in the order they are stored: the build gives them the box of the
/// whole repetition, so they sort together) are summarised as one box, as the repetition was
/// before it was cut: the hull of the pieces' boxes, cut to the region, and the placements of
/// all of them.
struct Merge {
    child: CellId,
    placement: Placement,
    /// The hull of the pieces so far, before the region cuts it.
    hull: Rect,
    /// Where the box is in `Walker::boxes`, once there is one.
    at: Option<usize>,
}

/// What a batch of polygons takes.
pub(crate) fn batch_bytes(b: &ShapeBatch) -> u64 {
    (b.points.len() * size_of::<Point>() + b.starts.len() * size_of::<u32>()) as u64
}

/// Counts a tile as inflated for as long as it lives.
struct TileGuard;

impl TileGuard {
    fn new() -> TileGuard {
        let live = TILES_LIVE.with(|c| {
            c.set(c.get() + 1);
            c.get()
        });
        TILES_PEAK.with(|p| p.set(p.get().max(live)));
        TileGuard
    }
}

impl Drop for TileGuard {
    fn drop(&mut self) {
        TILES_LIVE.with(|c| c.set(c.get().saturating_sub(1)));
    }
}

// ---------------------------------------------------------------------------------------
// Reading untiled cells from the source.
// ---------------------------------------------------------------------------------------

/// The source of an index, opened on first use. Cells are entered directly at the offset recorded
/// in the index, with no name tables (see `Source::read_cell_untabled`), so a query reads nothing
/// but the cells it needs.
struct SourceReader<'a> {
    idx: &'a Index,
    src: Option<Source<'a>>,
}

/// Reader limits for a query: those a build starts from, so that a record the build read (and
/// left in an untiled cell because it was too big for a block) can be read again.
fn read_options() -> ReadOptions {
    IndexOptions::default().read
}

impl<'a> SourceReader<'a> {
    fn new(idx: &'a Index) -> SourceReader<'a> {
        SourceReader { idx, src: None }
    }

    fn read_cell(&mut self, id: CellId, sink: &mut dyn FnMut(SourceEvent) -> Res<()>) -> Res<()> {
        let idx = self.idx;
        let info = idx.cell(id)?;
        if self.src.is_none() {
            self.src = Some(Source::open(idx.source_bytes(), &read_options())?);
        }
        let src = self.src.as_ref().expect("opened above");
        src.read_cell_untabled(info.name, info.source_range, sink)?;
        Ok(())
    }
}

fn resolve_text(idx: &Index, name: CellName) -> Res<String> {
    match name {
        CellName::Name(s) => Ok(s),
        CellName::Number(n) => Ok(idx.text_string(n)?.to_string()),
    }
}

/// An untiled cell's own geometry, decoded.
pub(crate) struct CellData {
    shapes: Vec<Shape>,
    texts: Vec<TextItem>,
    pub(crate) bytes: u64,
}

pub(crate) fn rep_bytes(rep: &Option<Rep>) -> u64 {
    match rep {
        Some(Rep::Explicit(v)) => 16 * v.len() as u64,
        _ => 0,
    }
}

/// Decoded cells kept for one query, least recently used out first.
struct CellCache {
    map: HashMap<u32, (Arc<CellData>, u64)>,
    /// Cell ids by last use.
    order: BTreeMap<u64, u32>,
    bytes: u64,
    budget: u64,
    clock: u64,
}

impl CellCache {
    fn new(budget: u64) -> CellCache {
        CellCache {
            map: HashMap::new(),
            order: BTreeMap::new(),
            bytes: 0,
            budget,
            clock: 0,
        }
    }

    fn get(&mut self, id: CellId) -> Option<Arc<CellData>> {
        self.clock += 1;
        let (data, stamp) = self.map.get_mut(&id.0)?;
        self.order.remove(stamp);
        *stamp = self.clock;
        self.order.insert(self.clock, id.0);
        Some(data.clone())
    }

    fn insert(&mut self, id: CellId, data: Arc<CellData>) {
        self.clock += 1;
        self.bytes += data.bytes;
        self.map.insert(id.0, (data, self.clock));
        self.order.insert(self.clock, id.0);
        while self.bytes > self.budget {
            let Some((_, oldest)) = self.order.pop_first() else {
                break;
            };
            if let Some((data, _)) = self.map.remove(&oldest) {
                self.bytes -= data.bytes;
            }
        }
    }
}

// ---------------------------------------------------------------------------------------
// The walk.
// ---------------------------------------------------------------------------------------

/// How many pixels across the cells are that shapes below the level of detail are sorted into
/// when `lod_tile_px` is set.
pub(crate) const DENSITY_CELL_PX: u64 = 4;

/// Shapes below the level of detail, summed per layer. `fixed` is the box every density is given
/// (a tile's bounds); without it, the union of what was added. With a `pitch` the shapes that
/// carry a box are sorted by where its centre falls on a grid of that many output units from
/// `origin` and each cell gets a density of its own, with the union of its boxes: shapes under a
/// pixel then stay near where they are instead of being spread over everything of their layer.
pub(crate) struct Dens {
    fixed: Option<Rect>,
    pitch: u64,
    origin: Point,
    map: BTreeMap<(LayerKey, i64, i64), DensSum>,
}

/// What a cell of a [`Dens`] holds: the shapes' count and area and the union of their boxes.
type DensSum = (u64, u64, Option<Rect>);

/// The cell a summary without a box goes to.
const UNSORTED: (i64, i64) = (i64::MIN, i64::MIN);

impl Dens {
    pub(crate) fn new(fixed: Option<Rect>) -> Dens {
        Dens {
            fixed,
            pitch: 0,
            origin: Point::new(0, 0),
            map: BTreeMap::new(),
        }
    }

    /// Sorts shapes into cells of `pitch` units from the region's corner (0 sorts none).
    pub(crate) fn sorted(fixed: Option<Rect>, pitch: u64, region: Option<&Rect>) -> Dens {
        Dens {
            pitch,
            origin: region.map_or(Point::new(0, 0), |r| r.min),
            ..Dens::new(fixed)
        }
    }

    fn cell_of(&self, bbox: Option<Rect>) -> (i64, i64) {
        let Some(b) = bbox.filter(|_| self.pitch > 0) else {
            return UNSORTED;
        };
        let index = |lo: i64, hi: i64, origin: i64| {
            let centre = (i128::from(lo) + i128::from(hi)) / 2;
            let cell = (centre - i128::from(origin)).div_euclid(i128::from(self.pitch));
            cell.clamp(i128::from(i64::MIN) + 1, i128::from(i64::MAX)) as i64
        };
        (
            index(b.min.x, b.max.x, self.origin.x),
            index(b.min.y, b.max.y, self.origin.y),
        )
    }

    pub(crate) fn add(&mut self, key: LayerKey, count: u64, area: u64, bbox: Option<Rect>) {
        let (cx, cy) = self.cell_of(bbox);
        let e = self.map.entry((key, cx, cy)).or_insert((0, 0, None));
        e.0 = e.0.saturating_add(count);
        e.1 = e.1.saturating_add(area);
        e.2 = match (e.2, bbox) {
            (Some(a), Some(b)) => Some(a.union(&b)),
            (a, b) => a.or(b),
        };
    }

    pub(crate) fn finish(self, region: Option<&Rect>, out: &mut Vec<Density>) {
        for ((key, cx, cy), (count, area, union)) in self.map {
            // A cell of sorted shapes is where they are; the rest take the fixed box.
            let sorted = (cx, cy) != UNSORTED;
            let Some(whole) = (if sorted { union } else { self.fixed.or(union) }) else {
                continue;
            };
            let bbox = match region {
                Some(r) => whole
                    .intersection(r)
                    .or_else(|| union.and_then(|u| u.intersection(r)))
                    .unwrap_or(whole),
                None => whole,
            };
            out.push(Density {
                key,
                bbox,
                count,
                area,
            });
        }
    }
}

/// The absolute area of a polygon by the shoelace formula, in square units.
fn polygon_area(points: &[Point]) -> f64 {
    let mut twice = 0.0f64;
    for (i, p) in points.iter().enumerate() {
        let n = points[(i + 1) % points.len()];
        twice += p.x as f64 * n.y as f64 - n.x as f64 * p.y as f64;
    }
    twice.abs() / 2.0
}

fn contains_rect(outer: &Rect, inner: &Rect) -> bool {
    outer.min.x <= inner.min.x
        && outer.min.y <= inner.min.y
        && outer.max.x >= inner.max.x
        && outer.max.y >= inner.max.y
}

pub(crate) fn area_of(r: &Rect) -> u64 {
    u64::try_from(r.area()).unwrap_or(u64::MAX)
}

/// The region in a cell's own coordinates: widened for the rounding of transformed points (what
/// culling uses), and as it is (what counts of copies use). `None` when it cannot be worked out,
/// which means no culling.
pub(crate) fn cell_region_of(t: &Transform, region: &Rect) -> Option<(Rect, Rect)> {
    let r = t.inverse()?.apply_rect(region)?;
    let mag = t.magnification.abs();
    let margin = ((1.0 / mag).ceil().min(1e15) as i64).saturating_add(8);
    let grow = |v: i64, by: i64| v.saturating_add(by);
    let wide = Rect {
        min: Point::new(grow(r.min.x, -margin), grow(r.min.y, -margin)),
        max: Point::new(grow(r.max.x, margin), grow(r.max.y, margin)),
    };
    Some((wide, r))
}

/// Hands `push` one [`Density`] per covered cell of each layer of `sums` that `q` allows, from the
/// stored coverage `grids` (one grid of `COVERAGE_GRID` squared bytes per summary, spanning
/// `bounds`) of a tile placed by `t`, `pool` cells square pooled into one (`pool` divides the
/// grid's side). A layer's shape count is shared out over its cells in proportion to their
/// coverage, so the counts add up to the tile's. A cell cut by the query's region keeps the
/// share of its area that is inside.
pub(crate) fn coverage_density_items(
    q: &Query,
    grids: &[u8],
    sums: &[TileSummaryRecord],
    bounds: &Rect,
    t: &Transform,
    pool: usize,
    push: &mut dyn FnMut(Density),
) -> Res<()> {
    let mut layers = sums.iter().enumerate().map(|(k, s)| {
        let key = LayerKey {
            layer: s.layer.get(),
            datatype: s.datatype.get(),
        };
        match grids.get(k * coverage::CELLS..(k + 1) * coverage::CELLS) {
            Some(grid) => Ok((key, s.count.get(), grid)),
            None => Err(IndexError::Corrupt {
                what: "tile coverage does not match its summaries",
                offset: 0,
            }),
        }
    });
    // The edges `coverage::cell_rect` would work out for every cell, worked out once.
    let xs = coverage::edges(bounds.min.x, bounds.max.x);
    let ys = coverage::edges(bounds.min.y, bounds.max.y);
    pooled_density_items(
        q,
        &mut layers,
        COVERAGE_GRID,
        &|x, y| Rect {
            min: Point::new(xs[x], ys[y]),
            max: Point::new(xs[x + 1], ys[y + 1]),
        },
        t,
        pool,
        push,
    )
}

/// The stored coverage `grids` of a tile part placed by `t` (laid out as for
/// [`coverage_density_items`]) as one [`CoverageGrid`] over `bounds`, `pool` cells square pooled
/// into one: what the densities of that function show, without an item for each covered cell.
/// A pooled cell's value is the mean of its cells, so it fills its cell as the density for it
/// fills its box (to within the rounding to a byte), and a pool with any coverage is not 0. The
/// grid holds the layers `q` allows that cover anything, and is not cut to the region. `None`
/// when the placement does not keep the grid square to the axes (see [`Orient::of`]) or its box
/// cannot be placed; `Some(None)` when nothing is left to show.
pub(crate) fn coverage_grid_of(
    q: &Query,
    grids: &[u8],
    sums: &[TileSummaryRecord],
    bounds: &Rect,
    t: &Transform,
    pool: usize,
) -> Res<Option<Option<CoverageGrid>>> {
    let (Some(orient), Some(bbox)) = (Orient::of(t), t.apply_rect(bounds)) else {
        return Ok(None);
    };
    let side = COVERAGE_GRID / pool;
    let cells_in = (pool * pool) as u32;
    let mut sum = vec![0u32; side * side];
    let mut layers = Vec::new();
    for (k, s) in sums.iter().enumerate() {
        let Some(grid) = grids.get(k * coverage::CELLS..(k + 1) * coverage::CELLS) else {
            return Err(IndexError::Corrupt {
                what: "tile coverage does not match its summaries",
                offset: 0,
            });
        };
        let key = LayerKey {
            layer: s.layer.get(),
            datatype: s.datatype.get(),
        };
        if !q.layers.allows(key) {
            continue;
        }
        sum.fill(0);
        for (y, row) in grid.as_chunks::<COVERAGE_GRID>().0.iter().enumerate() {
            let out = &mut sum[y / pool * side..][..side];
            for (o, run) in out.iter_mut().zip(row.chunks_exact(pool)) {
                *o += run.iter().map(|&v| u32::from(v)).sum::<u32>();
            }
        }
        if sum.iter().all(|&v| v == 0) {
            continue;
        }
        let cells: Box<[u8]> = sum
            .iter()
            .map(|&v| match v {
                0 => 0,
                v => ((v + cells_in / 2) / cells_in).clamp(1, 255) as u8,
            })
            .collect();
        layers.push(GridLayer {
            key: Some(key),
            cells,
            top: 255,
            count: s.count.get(),
        });
    }
    Ok(Some((!layers.is_empty()).then(|| CoverageGrid {
        bbox,
        side: side as u32,
        orient,
        layers: layers.into(),
    })))
}

/// The core of [`coverage_density_items`]: `layers` yields each layer's key, its shape count and
/// its `grid_side` squared grid (an error stops the walk), and `cell_rect(x, y)` is the box of
/// grid cell `(x, y)`. Used for the grids of a preview's scan coverage as well.
pub(crate) fn pooled_density_items(
    q: &Query,
    layers: &mut dyn Iterator<Item = Res<(LayerKey, u64, &[u8])>>,
    grid_side: usize,
    cell_rect: &dyn Fn(usize, usize) -> Rect,
    t: &Transform,
    pool: usize,
    push: &mut dyn FnMut(Density),
) -> Res<()> {
    let scale = t.magnification * t.magnification;
    let side = grid_side / pool;
    let mut pooled = vec![0u32; side * side];
    for layer in layers {
        let (key, count_all, grid) = layer?;
        if !q.layers.allows(key) {
            continue;
        }
        pooled.fill(0);
        for (y, row) in grid.chunks_exact(grid_side).take(grid_side).enumerate() {
            let out = &mut pooled[y / pool * side..][..side];
            for (o, run) in out.iter_mut().zip(row.chunks_exact(pool)) {
                *o += run.iter().map(|&v| u32::from(v)).sum::<u32>();
            }
        }
        let total: u64 = pooled.iter().map(|&v| u64::from(v)).sum();
        let (mut weight, mut given) = (0u64, 0u64);
        for (i, &v) in pooled.iter().enumerate() {
            if v == 0 {
                continue;
            }
            weight += u64::from(v);
            let upto = (u128::from(count_all) * u128::from(weight) / u128::from(total)) as u64;
            let count = upto - given;
            given = upto;
            let (x, y) = (i % side * pool, i / side * pool);
            let (lo, hi) = (cell_rect(x, y), cell_rect(x + pool - 1, y + pool - 1));
            let cell = Rect {
                min: lo.min,
                max: hi.max,
            };
            let Some(out) = t.apply_rect(&cell) else {
                continue;
            };
            let (shown, share) = match &q.region {
                Some(r) => match out.intersection(r) {
                    Some(c) => (c, c.area() as f64 / (out.area() as f64).max(1.0)),
                    None => continue,
                },
                None => (out, 1.0),
            };
            let fill = f64::from(v) / (255.0 * (pool * pool) as f64);
            let area = fill * cell.area() as f64 * scale * share;
            push(Density {
                key,
                bbox: shown,
                count,
                area: area.min(u64::MAX as f64) as u64,
            });
        }
    }
    Ok(())
}

/// The tiles whose loose bounds can meet `region`, in directory order, with their positions in the
/// cell's directory.
pub(crate) fn select_tiles<'t>(
    tiles: &'t [TileRecord],
    root: Point,
    log2_side: u8,
    leaf_level: u8,
    region: Option<&Rect>,
) -> Vec<(usize, &'t TileRecord)> {
    let Some(region) = region else {
        return tiles.iter().enumerate().collect();
    };
    let mut out = Vec::new();
    for level in 0..=leaf_level {
        let lo = tiles.partition_point(|t| t.level < level);
        let hi = tiles.partition_point(|t| t.level <= level);
        let row = &tiles[lo..hi];
        let (xs, ys) = tiles_touching(root, log2_side, level, region);
        if xs.is_empty() || ys.is_empty() {
            continue;
        }
        let at = |t: &TileRecord| (u64::from(t.ty.get()), u64::from(t.tx.get()));
        let (x0, x1) = (u64::from(xs.start), u64::from(xs.end));
        let (y0, y1) = (u64::from(ys.start), u64::from(ys.end));
        let mut pos = 0;
        while pos < row.len() {
            let (ty, tx) = at(&row[pos]);
            if ty >= y1 {
                break;
            }
            if ty < y0 {
                pos += row[pos..].partition_point(|t| at(t).0 < y0);
            } else if tx < x0 {
                pos += row[pos..].partition_point(|t| at(t) < (ty, x0));
            } else if tx >= x1 {
                pos += row[pos..].partition_point(|t| at(t) < (ty + 1, 0));
            } else {
                out.push((lo + pos, &row[pos]));
                pos += 1;
            }
        }
    }
    out
}

/// The box of cell `id` as a query with `hidden` left out draws it.
fn bbox_in(hidden: Option<&HiddenCells>, id: CellId, rec: &CellRecord) -> Option<Rect> {
    match hidden {
        Some(h) => h.bbox_of(id, rec),
        None => cell_bbox(rec),
    }
}

fn cell_bbox(rec: &CellRecord) -> Option<Rect> {
    (rec.flags.get() & CELL_HAS_BBOX != 0).then(|| Rect {
        min: Point::new(rec.bbox_min_x.get(), rec.bbox_min_y.get()),
        max: Point::new(rec.bbox_max_x.get(), rec.bbox_max_y.get()),
    })
}

/// The points of `geometry` moved by `offset` and transformed, into `buf`; `None` when a
/// coordinate leaves `i64` before the transform.
pub(crate) fn transform_geometry(
    geometry: &crate::model::Geometry,
    t: &Transform,
    offset: Point,
    buf: &mut Vec<Point>,
) -> Option<()> {
    buf.clear();
    let mut put = |p: Point| -> Option<()> {
        let x = i64::try_from(i128::from(p.x) + i128::from(offset.x)).ok()?;
        let y = i64::try_from(i128::from(p.y) + i128::from(offset.y)).ok()?;
        buf.push(t.apply(Point::new(x, y)));
        Some(())
    };
    match geometry {
        crate::model::Geometry::Rect(r) => {
            put(r.min)?;
            put(Point::new(r.max.x, r.min.y))?;
            put(r.max)?;
            put(Point::new(r.min.x, r.max.y))?;
        }
        crate::model::Geometry::Polygon(points) => {
            for &p in points {
                put(p)?;
            }
        }
    }
    Some(())
}

/// A transform that moves integer points to integer points with no rounding: a turn by a multiple
/// of a right angle, mirrored or not, a whole magnification and a whole displacement. Over
/// coordinates that pass [`Exact::fits`], [`Transform::apply`] gives exactly `linear(p) + (dx, dy)`,
/// so a copy of a shape moved by `o` is the transformed shape moved by `linear(o)`.
#[derive(Clone, Copy, Debug)]
struct Exact {
    /// `x' = a x + b y + dx`, `y' = c x + d y + dy`.
    a: i128,
    b: i128,
    c: i128,
    d: i128,
    dx: i128,
    dy: i128,
    mag: i128,
}

/// Below this every integer, and every sum of two of them, is exact in `f64` (2^53 with a bit
/// spare).
const EXACT_LIMIT: i128 = 1 << 52;

impl Exact {
    fn of(t: &Transform) -> Option<Exact> {
        let m = t.magnification;
        let whole = |v: f64| v.is_finite() && v.fract() == 0.0 && v.abs() < EXACT_LIMIT as f64;
        if !(whole(m) && (1.0..=f64::from(1u32 << 20)).contains(&m.abs())) {
            return None;
        }
        if !(whole(t.dx) && whole(t.dy)) {
            return None;
        }
        // Where the linear part takes the unit vectors. With a right angle the sine and cosine
        // are exactly 0 and 1 (see `Transform::apply_f64`), so these are 0 or the magnification;
        // anything else (a turn that is not quite a right angle, say) is not exact.
        let linear = Transform {
            dx: 0.0,
            dy: 0.0,
            ..*t
        };
        let (ax, ay) = linear.apply_f64(1.0, 0.0);
        let (bx, by) = linear.apply_f64(0.0, 1.0);
        let unit = |v: f64| v == 0.0 || v.abs() == m.abs();
        if ![ax, ay, bx, by].into_iter().all(unit) {
            return None;
        }
        let straight = ay == 0.0 && bx == 0.0 && ax != 0.0 && by != 0.0;
        let turned = ax == 0.0 && by == 0.0 && ay != 0.0 && bx != 0.0;
        if !(straight || turned) {
            return None;
        }
        Some(Exact {
            a: ax as i128,
            b: bx as i128,
            c: ay as i128,
            d: by as i128,
            dx: t.dx as i128,
            dy: t.dy as i128,
            mag: m.abs() as i128,
        })
    }

    /// Whether every point of `r` is moved exactly: each coordinate and its image well inside the
    /// whole numbers of `f64`.
    fn fits(&self, r: &Rect) -> bool {
        let big = [r.min.x, r.min.y, r.max.x, r.max.y]
            .into_iter()
            .map(|v| i128::from(v).abs())
            .max()
            .unwrap_or(0);
        big < EXACT_LIMIT && big * self.mag + self.dx.abs().max(self.dy.abs()) < EXACT_LIMIT
    }

    fn linear(&self, p: Point) -> Option<Point> {
        let (x, y) = (i128::from(p.x), i128::from(p.y));
        Some(Point::new(
            i64::try_from(self.a * x + self.b * y).ok()?,
            i64::try_from(self.c * x + self.d * y).ok()?,
        ))
    }

    fn apply(&self, p: Point) -> Option<Point> {
        let l = self.linear(p)?;
        Some(Point::new(
            i64::try_from(i128::from(l.x) + self.dx).ok()?,
            i64::try_from(i128::from(l.y) + self.dy).ok()?,
        ))
    }
}

/// The repeated shapes waiting in one layer's batch, and the copies they stand for, which count
/// towards the batch as if they were in it (see [`QueryOptions::keep_repetitions`]).
#[derive(Default)]
struct Kept {
    /// Each shape goes after this many of the batch's own polygons; `run` names the repetition a
    /// list of offsets is being filled from.
    parts: Vec<KeptPart>,
    polygons: u64,
    points: u64,
}

struct KeptPart {
    after: usize,
    run: u64,
    shape: RepeatedShape,
}

impl Kept {
    /// What the copies would take in a batch, as [`batch_bytes`] counts.
    fn bytes(&self) -> u64 {
        self.points
            .saturating_mul(size_of::<Point>() as u64)
            .saturating_add(self.polygons.saturating_mul(size_of::<u32>() as u64))
    }
}

/// Polygons `from..to` of `b`.
fn batch_slice(b: &ShapeBatch, from: usize, to: usize) -> ShapeBatch {
    let base = b.starts[from];
    ShapeBatch {
        key: b.key,
        starts: b.starts[from..=to].iter().map(|s| s - base).collect(),
        points: b.points[base as usize..b.starts[to] as usize].to_vec(),
    }
}

/// The copies `from..to` of a grid of `cols` x `rows` (rows changing fastest) as index ranges:
/// the rest of a first column, whole columns, the start of a last one.
fn grid_pieces(
    cols: &Range<u64>,
    rows: &Range<u64>,
    from: u64,
    to: u64,
) -> Vec<(Range<u64>, Range<u64>)> {
    let nr = rows.end - rows.start;
    let (i0, j0) = (from / nr, from % nr);
    let (i1, j1) = (to / nr, to % nr);
    let col = |i: u64| cols.start + i..cols.start + i + 1;
    let row = |a: u64, b: u64| rows.start + a..rows.start + b;
    if i0 == i1 {
        return vec![(col(i0), row(j0, j1))];
    }
    let mut out = Vec::with_capacity(3);
    let mut full = i0;
    if j0 != 0 {
        out.push((col(i0), row(j0, nr)));
        full += 1;
    }
    if i1 > full {
        out.push((cols.start + full..cols.start + i1, row(0, nr)));
    }
    if j1 != 0 {
        out.push((col(i1), row(0, j1)));
    }
    out
}

struct Walker<'a> {
    idx: &'a Index,
    q: &'a Query,
    opts: &'a QueryOptions,
    sink: &'a mut dyn QuerySink,
    ctx: QueryContext<'a>,
    /// What the shared cache's cells and rasters are tied to; `None` without a cache.
    cell_ident: Option<Ident>,
    raster_ident: Option<Ident>,
    stats: QueryStats,
    stopped: bool,
    /// The cells entered and not yet left.
    chain: Vec<CellId>,
    shapes: BTreeMap<LayerKey, ShapeBatch>,
    /// Repeated shapes waiting with the polygons of their layer. A layer here always has an entry
    /// in `shapes` (empty, perhaps), so a flush finds it.
    kept: BTreeMap<LayerKey, Kept>,
    /// Numbers the repetitions kept, so that a list of offsets is only extended by its own.
    runs: u64,
    texts: Vec<TextHit>,
    dens: Vec<Density>,
    boxes: Vec<CellBox>,
    hits: Vec<InstanceHit>,
    /// Cells reached under a transform that does not move the grid onto itself, in the order first
    /// met, with a set beside them so a cell placed a million times is reported once.
    rounds: Vec<Rounded>,
    rounded_cells: HashSet<CellId>,
    cache: CellCache,
    src: SourceReader<'a>,
    /// The region in the current cell's own coordinates, unwidened.
    exact: Option<Rect>,
    /// Ghost instances per cell, decoded once.
    ghosts: HashMap<u32, u64>,
    /// Repetition offsets tested so far.
    tested: u64,
    scratch: Vec<Point>,
    grids: Vec<CoverageGrid>,
    rasters: RasterCache,
    /// Cells with too many layers to raster, so that they are not tried again.
    refused: HashSet<(u32, usize)>,
    /// Cell rasters being built around this walk.
    nesting: u32,
    /// The deepest level `visit` has been called at.
    deepest: u32,
    /// Bytes the polygons and texts waiting for the next events take; past [`PENDING_BYTES`]
    /// they are all sent, so that a layer's batch of big polygons, or a text with a long string
    /// repeated, cannot grow without bound before it is full.
    pending: u64,
    /// Bytes the coverage grids waiting for the next event take; counted with `pending` for when
    /// to send, and sent with the rest.
    grid_bytes: u64,
    /// Bytes of the instance blocks decoded and still being walked, by the walk and the walks
    /// it is inside: a block is decoded within what `QueryOptions::held_bytes` leaves of them.
    held: u64,
    /// What the instance hits waiting for the next event take, part of `pending`.
    hit_bytes: u64,
    /// The box being built of the pieces of one explicit repetition the build cut up; see
    /// [`Merge`].
    merge: Option<Merge>,
    /// A cap on the depth limit under the options', for the query that builds a raster: what is
    /// left of the outer walk's, so the two together are never deeper than one walk may be.
    cap: u32,
    /// How many steps of [`QueryContext::context`]'s chain the cell being walked is reached by,
    /// when it is reached by its first steps: the chain's length for the copy it names and
    /// everything below it. `None` off the chain.
    on_path: Option<usize>,
    /// How many steps of the chain have had their copy found: a step names one copy, so once it
    /// is found a copy standing on it, or a placement like it in every way, is not that step.
    named: usize,
    /// For a query of only some layers, whether a cell or anything under it holds a shape or a
    /// text the query delivers, worked out from the stored counts once per cell
    /// ([`holds_wanted`](Self::holds_wanted)).
    wanted: HashMap<CellId, bool>,
}

impl<'a> Walker<'a> {
    fn send(&mut self, e: QueryEvent) {
        if self.stopped {
            return;
        }
        match &e {
            QueryEvent::Shapes(b) => self.stats.shapes += (b.starts.len() - 1) as u64,
            QueryEvent::Texts(v) => self.stats.texts += v.len() as u64,
            QueryEvent::CellBoxes(v) => self.stats.cell_boxes += v.len() as u64,
            QueryEvent::Densities(v) => self.stats.densities += v.len() as u64,
            QueryEvent::Coverage(v) => self.stats.coverage_grids += v.len() as u64,
            QueryEvent::Instances(_) => {}
            QueryEvent::Rounded(v) => self.stats.rounded_cells += v.len() as u64,
            QueryEvent::Repeated(r) => {
                self.stats.repeated += 1;
                self.stats.repeated_copies += r.copies();
            }
        }
        if self.sink.event(e) == Control::Stop {
            self.stopped = true;
            self.stats.stopped = true;
        }
    }

    fn batch(&self) -> usize {
        self.opts.batch_shapes.max(1)
    }

    /// Ends the walk as cancelled: every loop already ends on `stopped`.
    fn cancel(&mut self) {
        self.stopped = true;
        self.stats.stopped = true;
        self.stats.cancelled = true;
    }

    /// Whether the walk is over, because the sink stopped it or its flag was cancelled (which
    /// this notices and records).
    fn check_cancel(&mut self) -> bool {
        if !self.stopped && self.ctx.cancel.is_some_and(CancelFlag::is_cancelled) {
            self.cancel();
        }
        self.stopped
    }

    /// Ends the offsets of a repetition: the walk is cancelled if they were, and what they
    /// tested is spent.
    fn end_offsets(&mut self, offsets: &Offsets<'_>) -> Res<()> {
        if offsets.cancelled {
            self.cancel();
        }
        self.spend(offsets.tested, offsets.exceeded)
    }

    fn flush_shapes(&mut self) {
        // Hits waiting for their event are not sent with the shapes.
        self.pending = self.hit_bytes;
        for (key, batch) in std::mem::take(&mut self.shapes) {
            if batch.starts.len() > 1 || self.kept.contains_key(&key) {
                self.send_layer(batch);
            }
        }
        // Every kept layer has a batch, so nothing is left; this only keeps the walk safe if
        // that were ever not so.
        for (key, _) in std::mem::take(&mut self.kept) {
            let empty = ShapeBatch {
                key,
                starts: vec![0],
                points: Vec::new(),
            };
            self.send_layer(empty);
        }
        if !self.texts.is_empty() {
            let texts = std::mem::take(&mut self.texts);
            self.send(QueryEvent::Texts(texts));
        }
    }

    fn flush_rest(&mut self) {
        if !self.boxes.is_empty() {
            self.merge = None;
            let v = std::mem::take(&mut self.boxes);
            self.send(QueryEvent::CellBoxes(v));
        }
        if !self.dens.is_empty() {
            let v = std::mem::take(&mut self.dens);
            self.send(QueryEvent::Densities(v));
        }
        self.flush_grids();
        if !self.hits.is_empty() {
            let v = std::mem::take(&mut self.hits);
            self.send(QueryEvent::Instances(v));
        }
        if !self.rounds.is_empty() {
            let v = std::mem::take(&mut self.rounds);
            self.send(QueryEvent::Rounded(v));
        }
    }

    fn flush_grids(&mut self) {
        self.grid_bytes = 0;
        if !self.grids.is_empty() {
            let v = std::mem::take(&mut self.grids);
            self.send(QueryEvent::Coverage(v));
        }
    }

    fn push_grid(&mut self, grid: CoverageGrid) {
        self.grid_bytes = self.grid_bytes.saturating_add(grid.bytes());
        self.grids.push(grid);
        if self.grids.len() >= self.batch() {
            self.flush_grids();
        } else {
            self.flush_if_full();
        }
    }

    fn flush_all(&mut self) {
        self.flush_shapes();
        self.flush_rest();
    }

    fn push_dens(&mut self, dens: Dens) {
        let region = self.q.region;
        dens.finish(region.as_ref(), &mut self.dens);
        if self.dens.len() >= self.batch() {
            let v = std::mem::take(&mut self.dens);
            self.send(QueryEvent::Densities(v));
        }
    }

    fn name_of(&self, id: CellId) -> String {
        self.idx
            .cell(id)
            .map_or_else(|_| format!("cell {}", id.0), |c| c.name.to_string())
    }

    /// The box of `id` as this query draws it: with its hidden cells left out, when it has any.
    fn bbox(&self, id: CellId, rec: &CellRecord) -> Option<Rect> {
        bbox_in(self.ctx.hidden, id, rec)
    }

    fn overflow(&self, id: CellId) -> IndexError {
        IndexError::CoordinateOverflow {
            cell: self.name_of(id),
        }
    }

    fn budget(&self) -> u64 {
        self.opts.max_instances.saturating_sub(self.tested)
    }

    fn spend(&mut self, tested: u64, exceeded: bool) -> Res<()> {
        self.tested = self.tested.saturating_add(tested);
        if exceeded || self.tested > self.opts.max_instances {
            return Err(IndexError::BudgetExceeded {
                what: INSTANCES_TESTED,
            });
        }
        Ok(())
    }

    fn run(&mut self) -> Res<()> {
        let q = self.q;
        if self.check_cancel() {
            return Ok(());
        }
        self.idx.cell_record(q.top)?;
        match q.form {
            ResultForm::Flat => self.visit(q.top, &q.transform, 0)?,
            ResultForm::Hierarchical => self.hierarchical()?,
        }
        if !self.stopped {
            self.flush_all();
        }
        Ok(())
    }

    // Own geometry.

    fn cell_data(&mut self, id: CellId) -> Res<Arc<CellData>> {
        if let Some(data) = self.cache.get(id) {
            self.stats.cache_hits += 1;
            return Ok(data);
        }
        if let (Some(shared), Some(ident)) = (self.ctx.cache, &self.cell_ident)
            && let Some(data) = shared.cell(ident, id)
        {
            self.stats.shared_cache_hits += 1;
            self.cache.insert(id, Arc::clone(&data));
            return Ok(data);
        }
        let idx = self.idx;
        let mut data = CellData {
            shapes: Vec::new(),
            texts: Vec::new(),
            bytes: 0,
        };
        self.src.read_cell(id, &mut |ev| {
            match ev {
                SourceEvent::Shape(s) => {
                    data.bytes += 64
                        + 16 * match &s.geometry {
                            crate::model::Geometry::Rect(_) => 2,
                            crate::model::Geometry::Polygon(p) => p.len() as u64,
                        }
                        + rep_bytes(&s.rep);
                    data.shapes.push(s);
                }
                SourceEvent::Text(t) => {
                    let string = resolve_text(idx, t.string)?;
                    data.bytes += 64 + string.len() as u64 + rep_bytes(&t.rep);
                    data.texts.push(TextItem {
                        key: t.key,
                        string,
                        at: t.at,
                        rep: t.rep,
                        properties: t.properties,
                    });
                }
                _ => {}
            }
            Ok(())
        })?;
        self.stats.source_cells_read += 1;
        // The read above ended, or returned its error: only a whole cell gets here.
        let data = Arc::new(data);
        self.cache.insert(id, data.clone());
        if let (Some(shared), Some(ident)) = (self.ctx.cache, &self.cell_ident) {
            shared.put_cell(ident, id, &data);
        }
        Ok(data)
    }

    /// Emits (or sums into `dens`) the copies of one shape.
    fn shape(
        &mut self,
        s: &Shape,
        t: &Transform,
        cr: Option<&Rect>,
        min_feature: u64,
        dens: &mut Dens,
        cell: CellId,
    ) -> Res<()> {
        let q = self.q;
        if !q.layers.allows(s.key) {
            return Ok(());
        }
        let base = s.geometry.bbox();
        if let (Some(cr), Some(e)) = (cr, rep_bbox(&base, s.rep.as_ref()))
            && !e.intersects(cr)
        {
            return Ok(());
        }
        let mut buf = std::mem::take(&mut self.scratch);
        let r = self.shape_copies(s, t, cr, min_feature, dens, cell, &base, &mut buf);
        self.scratch = buf;
        r
    }

    #[allow(clippy::too_many_arguments)]
    fn shape_copies(
        &mut self,
        s: &Shape,
        t: &Transform,
        cr: Option<&Rect>,
        min_feature: u64,
        dens: &mut Dens,
        cell: CellId,
        base: &Rect,
        buf: &mut Vec<Point>,
    ) -> Res<()> {
        let region = self.q.region;
        if min_feature > 0 && s.rep.is_some() {
            // The first copy stands for all of them: too small, and the whole repetition is
            // summed without visiting its copies.
            transform_geometry(&s.geometry, t, Point::new(0, 0), buf)
                .ok_or_else(|| self.overflow(cell))?;
            let first = Rect::bounding(buf.iter().copied()).ok_or_else(|| self.overflow(cell))?;
            if first.max_side() < min_feature {
                let (n, tested, exceeded) =
                    count_offsets(base, s.rep.as_ref(), self.exact.as_ref(), self.budget());
                self.spend(tested, exceeded)?;
                if n > 0 {
                    let whole = rep_bbox(base, s.rep.as_ref())
                        .and_then(|e| t.apply_rect(&e))
                        .and_then(|e| region.map_or(Some(e), |r| e.intersection(&r)));
                    // The copies' own area (as a lone copy gives it), never more than their
                    // box: a sparse array is not a slab.
                    let each = area_of(&first);
                    let area = whole
                        .as_ref()
                        .map_or(0, |w| area_of(w).min(each.saturating_mul(n)));
                    dens.add(s.key, n, area, whole);
                }
                return Ok(());
            }
        }
        if self.opts.keep_repetitions > 0
            && let Some(rep) = s.rep.as_ref()
            && rep.count() >= self.opts.keep_repetitions
            && let Some(exact) = Exact::of(t)
            && self.kept_shape(s, rep, &exact, t, cr, cell, base, buf)?
        {
            return Ok(());
        }
        let mut offsets =
            Offsets::new(base, s.rep.as_ref(), cr, self.budget()).with_cancel(self.ctx.cancel);
        for off in offsets.by_ref() {
            transform_geometry(&s.geometry, t, off, buf).ok_or_else(|| self.overflow(cell))?;
            let bb = Rect::bounding(buf.iter().copied()).ok_or_else(|| self.overflow(cell))?;
            if region.is_some_and(|r| !bb.intersects(&r)) {
                continue;
            }
            if min_feature > 0 && bb.max_side() < min_feature {
                dens.add(s.key, 1, area_of(&bb), Some(bb));
                continue;
            }
            self.emit_polygon(s.key, buf);
            if self.stopped {
                break;
            }
        }
        self.end_offsets(&offsets)
    }

    /// Sends the copies of `s` as repeated shapes, if they can be moved exactly (see
    /// [`QueryOptions::keep_repetitions`]); `false` when they cannot, and nothing was sent or
    /// spent. The copies are those the expanded query would send, added to the layer's batch as
    /// it would add them, one batch's worth (or what the pending bytes leave) at a time.
    #[allow(clippy::too_many_arguments)]
    fn kept_shape(
        &mut self,
        s: &Shape,
        rep: &Rep,
        exact: &Exact,
        t: &Transform,
        cr: Option<&Rect>,
        cell: CellId,
        base: &Rect,
        buf: &mut Vec<Point>,
    ) -> Res<bool> {
        let Some(whole) = rep_bbox(base, Some(rep)) else {
            return Ok(false);
        };
        if !exact.fits(&whole) {
            return Ok(false);
        }
        if transform_geometry(&s.geometry, t, Point::new(0, 0), buf).is_none() {
            return Ok(false);
        }
        let m = buf.len() as u64;
        if m == 0 || m > u64::from(u32::MAX) / 2 {
            return Ok(false);
        }
        // The rounding transform and the integer one agree on the shape itself.
        let mut same = true;
        let mut at = 0;
        let mut check = |p: Point| {
            same &= exact.apply(p) == buf.get(at).copied();
            at += 1;
        };
        match &s.geometry {
            crate::model::Geometry::Rect(r) => {
                check(r.min);
                check(Point::new(r.max.x, r.min.y));
                check(r.max);
                check(Point::new(r.min.x, r.max.y));
            }
            crate::model::Geometry::Polygon(points) => points.iter().copied().for_each(check),
        }
        if !same {
            return Ok(false);
        }
        let points = buf.clone();
        let Some(b) = Rect::bounding(points.iter().copied()) else {
            return Ok(false);
        };
        let region = self.q.region;
        if let Rep::Grid {
            cols,
            rows,
            col_step,
            row_step,
        } = rep
        {
            let (Some(lc), Some(lr)) = (exact.linear(*col_step), exact.linear(*row_step)) else {
                return Ok(false);
            };
            // Exact ranges: along the axes, or a single row or column (see `index_range`).
            let along = (lc.y == 0 && lr.x == 0 && lc.x != 0 && lr.y != 0)
                || (lc.x == 0 && lr.y == 0 && lc.y != 0 && lr.x != 0)
                || *rows == 1
                || *cols == 1;
            let range = match region {
                None => Some(GridRange {
                    cols: 0..*cols,
                    rows: 0..*rows,
                }),
                Some(r) if along => index_range(&b, *cols, *rows, lc, lr, &r),
                Some(_) => None,
            };
            if let Some(range) = range {
                self.kept_grid(s.key, &points, range, lc, lr)?;
                return Ok(true);
            }
        }
        // Any other grid, and explicit offsets: the copies the expanded query visits, in its
        // order, each kept if it meets the region in output coordinates.
        self.runs += 1;
        let run = self.runs;
        let mut offsets =
            Offsets::new(base, Some(rep), cr, self.budget()).with_cancel(self.ctx.cancel);
        for off in offsets.by_ref() {
            let out = exact.linear(off).ok_or_else(|| self.overflow(cell))?;
            let bb = b
                .translate(out.x, out.y)
                .ok_or_else(|| self.overflow(cell))?;
            if region.is_some_and(|r| !bb.intersects(&r)) {
                continue;
            }
            self.room_for_copies(s.key, m, 1);
            self.list_offset(s.key, run, &points, out);
            self.copies_added(s.key, 1, m);
            if self.stopped {
                break;
            }
        }
        self.end_offsets(&offsets)?;
        Ok(true)
    }

    /// The copies of a grid in `range` as repeated shapes of index ranges, charged to the query's
    /// budget first.
    fn kept_grid(
        &mut self,
        key: LayerKey,
        points: &[Point],
        range: GridRange,
        lc: Point,
        lr: Point,
    ) -> Res<()> {
        let nr = range.rows.end - range.rows.start;
        let total = (range.cols.end - range.cols.start).saturating_mul(nr);
        self.spend(total, false)?;
        let m = points.len() as u64;
        let mut done = 0;
        while done < total && !self.stopped {
            let n = self.room_for_copies(key, m, total - done);
            let after = self.batch_polygons(key);
            for (cols, rows) in grid_pieces(&range.cols, &range.rows, done, done + n) {
                self.kept.entry(key).or_default().parts.push(KeptPart {
                    after,
                    run: 0,
                    shape: RepeatedShape {
                        key,
                        points: points.to_vec(),
                        offsets: RepOffsets::Grid {
                            cols,
                            rows,
                            col_step: lc,
                            row_step: lr,
                            origin: Point::new(0, 0),
                        },
                    },
                });
            }
            self.copies_added(key, n, m);
            done += n;
            if self.check_cancel() {
                break;
            }
        }
        Ok(())
    }

    /// Polygons of `key`'s own batch so far.
    fn batch_polygons(&self, key: LayerKey) -> usize {
        self.shapes.get(&key).map_or(0, |b| b.starts.len() - 1)
    }

    /// Adds one offset to the list being filled for repetition `run` in `key`'s batch, or starts
    /// a new list where the batch has moved on.
    fn list_offset(&mut self, key: LayerKey, run: u64, points: &[Point], off: Point) {
        let after = self.batch_polygons(key);
        let kept = self.kept.entry(key).or_default();
        if let Some(last) = kept.parts.last_mut()
            && last.run == run
            && last.after == after
            && let RepOffsets::List(v) = &mut last.shape.offsets
        {
            v.push(off);
            return;
        }
        kept.parts.push(KeptPart {
            after,
            run,
            shape: RepeatedShape {
                key,
                points: points.to_vec(),
                offsets: RepOffsets::List(vec![off]),
            },
        });
    }

    /// How many of `n` copies of `m` points can go into `key`'s batch before `emit_polygon`, adding
    /// them one by one, would send something: the batch, for its points (sent here first, as it
    /// would be) or its polygons, or everything, for the pending bytes. At least one.
    fn room_for_copies(&mut self, key: LayerKey, m: u64, n: u64) -> u64 {
        let point_limit = u64::from(u32::MAX);
        let fill = |w: &Self| {
            let (kp, kpts) = w.kept_counts(key);
            let own = w.shapes.get(&key);
            (
                own.map_or(0, |b| b.starts.len() as u64 - 1) + kp,
                own.map_or(0, |b| b.points.len() as u64) + kpts,
            )
        };
        if fill(self).1 + m > point_limit {
            self.send_layer_now(key);
        }
        let (polygons, points) = fill(self);
        let by_points = ((point_limit - points.min(point_limit)) / m).max(1);
        let by_batch = (self.batch() as u64).saturating_sub(polygons).max(1);
        let per = m * size_of::<Point>() as u64 + size_of::<u32>() as u64;
        let used = self.pending.saturating_add(self.grid_bytes);
        let by_pending = if used > PENDING_BYTES {
            1
        } else {
            (PENDING_BYTES - used) / per + 1
        };
        n.min(by_points).min(by_batch).min(by_pending)
    }

    /// Counts `n` copies of `m` points into `key`'s batch, as `emit_polygon` would count `n`
    /// polygons, and sends what it would send after the last of them.
    fn copies_added(&mut self, key: LayerKey, n: u64, m: u64) {
        let kept = self.kept.entry(key).or_default();
        kept.polygons += n;
        kept.points += n * m;
        let polygons = kept.polygons;
        let own = self.shapes.entry(key).or_insert_with(|| ShapeBatch {
            key,
            starts: vec![0],
            points: Vec::new(),
        });
        let starts = own.starts.len() as u64 + polygons;
        let per = m * size_of::<Point>() as u64 + size_of::<u32>() as u64;
        self.pending = self.pending.saturating_add(n.saturating_mul(per));
        if starts > self.batch() as u64 {
            self.send_layer_now(key);
        }
        self.flush_if_full();
    }

    fn emit_polygon(&mut self, key: LayerKey, points: &[Point]) {
        let limit = self.batch() as u64;
        let (_, kept_points) = self.kept_counts(key);
        let full = {
            let batch = self.shapes.entry(key).or_insert_with(|| ShapeBatch {
                key,
                starts: vec![0],
                points: Vec::new(),
            });
            batch.points.len() as u64 + kept_points + points.len() as u64 > u64::from(u32::MAX)
        };
        if full {
            self.send_layer_now(key);
        }
        let (kept_polygons, _) = self.kept_counts(key);
        let batch = self.shapes.entry(key).or_insert_with(|| ShapeBatch {
            key,
            starts: vec![0],
            points: Vec::new(),
        });
        batch.points.extend_from_slice(points);
        batch.starts.push(batch.points.len() as u32);
        let starts = batch.starts.len() as u64;
        self.pending = self
            .pending
            .saturating_add((size_of_val(points) + size_of::<u32>()) as u64);
        if starts + kept_polygons > limit {
            self.send_layer_now(key);
        }
        self.flush_if_full();
    }

    /// The copies of repeated shapes waiting in `key`'s batch: polygons and points.
    fn kept_counts(&self, key: LayerKey) -> (u64, u64) {
        self.kept
            .get(&key)
            .map_or((0, 0), |k| (k.polygons, k.points))
    }

    /// Sends `key`'s batch now, alone, as `emit_polygon` does when it is full.
    fn send_layer_now(&mut self, key: LayerKey) {
        if let Some(b) = self.shapes.remove(&key) {
            let kept = self.kept.get(&key).map_or(0, Kept::bytes);
            self.pending = self
                .pending
                .saturating_sub(batch_bytes(&b).saturating_add(kept));
            self.send_layer(b);
        }
    }

    /// Sends a layer's batch with the repeated shapes waiting in it, each where its copies would
    /// have been: the polygons before it, the shape, the polygons after.
    fn send_layer(&mut self, b: ShapeBatch) {
        let Some(kept) = self.kept.remove(&b.key) else {
            self.send(QueryEvent::Shapes(b));
            return;
        };
        let n = b.starts.len() - 1;
        let mut from = 0;
        for part in kept.parts {
            let at = part.after.min(n);
            if at > from {
                self.send(QueryEvent::Shapes(batch_slice(&b, from, at)));
            }
            from = at;
            self.send(QueryEvent::Repeated(part.shape));
        }
        if from < n {
            self.send(QueryEvent::Shapes(if from == 0 {
                b
            } else {
                batch_slice(&b, from, n)
            }));
        }
    }

    /// Sends what is waiting once it takes more than `block_bytes`.
    fn flush_if_full(&mut self) {
        if self.pending.saturating_add(self.grid_bytes) > PENDING_BYTES && !self.stopped {
            self.flush_shapes();
            self.flush_grids();
        }
    }

    fn text(&mut self, tx: &TextItem, t: &Transform, cr: Option<&Rect>, cell: CellId) -> Res<()> {
        let q = self.q;
        if !q.texts || !q.layers.allows(tx.key) {
            return Ok(());
        }
        let base = Rect {
            min: tx.at,
            max: tx.at,
        };
        if let (Some(cr), Some(e)) = (cr, rep_bbox(&base, tx.rep.as_ref()))
            && !e.intersects(cr)
        {
            return Ok(());
        }
        let mut offsets =
            Offsets::new(&base, tx.rep.as_ref(), cr, self.budget()).with_cancel(self.ctx.cancel);
        for off in offsets.by_ref() {
            let (Ok(x), Ok(y)) = (
                i64::try_from(i128::from(tx.at.x) + i128::from(off.x)),
                i64::try_from(i128::from(tx.at.y) + i128::from(off.y)),
            ) else {
                return Err(self.overflow(cell));
            };
            let at = t.apply(Point::new(x, y));
            if q.region.is_some_and(|r| !r.contains(at)) {
                continue;
            }
            self.texts.push(TextHit {
                key: tx.key,
                string: tx.string.clone(),
                at,
            });
            self.pending = self
                .pending
                .saturating_add((tx.string.len() + size_of::<TextHit>()) as u64);
            self.flush_if_full();
            if self.stopped {
                break;
            }
            if self.texts.len() >= self.batch() {
                let v = std::mem::take(&mut self.texts);
                let held: usize = v
                    .iter()
                    .map(|t| t.string.len() + size_of::<TextHit>())
                    .sum();
                self.pending = self.pending.saturating_sub(held as u64);
                self.send(QueryEvent::Texts(v));
                if self.stopped {
                    break;
                }
            }
        }
        self.end_offsets(&offsets)
    }

    /// The size of the cells shapes below the level of detail are sorted into, in output units: a
    /// few pixels with the level of detail above the instance on, 0 (one density to a layer)
    /// otherwise.
    fn density_pitch(&self, min_feature: u64) -> u64 {
        if self.opts.lod_tile_px > 0 {
            min_feature.saturating_mul(DENSITY_CELL_PX)
        } else {
            0
        }
    }

    fn own(
        &mut self,
        id: CellId,
        rec: &CellRecord,
        t: &Transform,
        cr: Option<&Rect>,
        min_feature: u64,
    ) -> Res<()> {
        self.note_rounding(id, rec, t);
        if rec.flags.get() & CELL_TILED != 0 {
            self.own_tiled(id, rec, t, cr, min_feature)
        } else {
            if rec.shape_records.get() == 0 && rec.text_records.get() == 0 {
                return Ok(());
            }
            let data = self.cell_data(id)?;
            let mut dens = Dens::sorted(
                None,
                self.density_pitch(min_feature),
                self.q.region.as_ref(),
            );
            for s in &data.shapes {
                self.shape(s, t, cr, min_feature, &mut dens, id)?;
                if self.stopped {
                    return Ok(());
                }
            }
            for tx in &data.texts {
                self.text(tx, t, cr, id)?;
                if self.stopped {
                    return Ok(());
                }
            }
            self.push_dens(dens);
            self.flush_shapes();
            Ok(())
        }
    }

    /// Records that `id`'s geometry is being rounded, if it is and if it has any.
    ///
    /// Once per cell: the same cell placed a thousand times at the same angle is one fact about
    /// the answer, not a thousand. Cheap enough to ask per visit - it is a handful of float
    /// comparisons - and asked here rather than per shape so a cell of a million polygons pays it
    /// once.
    fn note_rounding(&mut self, id: CellId, rec: &CellRecord, t: &Transform) {
        let holds_geometry = rec.shape_records.get() > 0 || rec.flags.get() & CELL_TILED != 0;
        if !holds_geometry || Exact::of(t).is_some() || !self.rounded_cells.insert(id) {
            return;
        }
        let box_ = Rect {
            min: Point::new(rec.bbox_min_x.get(), rec.bbox_min_y.get()),
            max: Point::new(rec.bbox_max_x.get(), rec.bbox_max_y.get()),
        };
        self.rounds.push(Rounded {
            cell: id,
            at: t.apply_rect(&box_),
        });
    }

    fn own_tiled(
        &mut self,
        id: CellId,
        rec: &CellRecord,
        t: &Transform,
        cr: Option<&Rect>,
        min_feature: u64,
    ) -> Res<()> {
        let idx = self.idx;
        let root = Point::new(rec.tile_root_x.get(), rec.tile_root_y.get());
        let (log2, leaf) = (rec.tile_log2_side, rec.tile_leaf_level);
        let picked = select_tiles(idx.tiles(id)?, root, log2, leaf, cr);
        let same = |a: &TileRecord, b: &TileRecord| {
            (a.level, a.tx.get(), a.ty.get()) == (b.level, b.tx.get(), b.ty.get())
        };
        let mut at = 0;
        while at < picked.len() {
            let mut end = at + 1;
            while end < picked.len() && same(picked[at].1, picked[end].1) {
                end += 1;
            }
            self.tile_group(id, &picked[at..end], (root, log2), t, cr, min_feature)?;
            if self.stopped {
                return Ok(());
            }
            at = end;
        }
        Ok(())
    }

    /// The parts of one tile, with their positions in the cell's tile directory.
    fn tile_group(
        &mut self,
        id: CellId,
        parts: &[(usize, &TileRecord)],
        (root, log2): (Point, u8),
        t: &Transform,
        cr: Option<&Rect>,
        min_feature: u64,
    ) -> Res<()> {
        let idx = self.idx;
        let q = self.q;
        let first = parts[0].1;
        let key = TileKey {
            level: first.level,
            tx: first.tx.get(),
            ty: first.ty.get(),
        };
        // A tile this small, below the root, is summarised without being inflated; one whose
        // coverage cells are this small is drawn from its grids.
        let px = f64::from(self.opts.lod_tile_px);
        let side = 2f64.powi(i32::from(log2.saturating_sub(first.level))) * t.magnification.abs();
        let reach = min_feature as f64;
        let small = min_feature > 0 && first.level >= 1 && side < px.max(1.0) * reach;
        // A coverage cell is two tile sides over the grid's width; neighbouring cells are pooled
        // while they stay within the reach.
        let cell = 2.0 * side / COVERAGE_GRID as f64;
        let by_grid = min_feature > 0 && px > 0.0 && !small && cell <= px * reach;
        let pool = [8usize, 4, 2]
            .into_iter()
            .find(|&f| cell * f as f64 <= px * reach)
            .unwrap_or(1);
        let loose = loose_tile_bounds(root, log2, key);
        let fixed = (min_feature > 0)
            .then(|| {
                let out = t.apply_rect(&loose)?;
                q.region.map_or(Some(out), |r| out.intersection(&r))
            })
            .flatten();
        let mut dens = Dens::sorted(fixed, self.density_pitch(min_feature), q.region.as_ref());
        let scale = t.magnification * t.magnification;
        for &(n, part) in parts {
            if self.check_cancel() {
                return Ok(());
            }
            let sums = idx.tile_summaries(part)?;
            let wants_texts = q.texts && part.text_count.get() > 0;
            if !q.layers.allows_any(sums.iter().map(|s| LayerKey {
                layer: s.layer.get(),
                datatype: s.datatype.get(),
            })) && !wants_texts
            {
                continue;
            }
            let mut texts_only = false;
            if small {
                for s in sums {
                    let k = LayerKey {
                        layer: s.layer.get(),
                        datatype: s.datatype.get(),
                    };
                    if q.layers.allows(k) {
                        let area = (s.area.get() as f64 * scale).min(u64::MAX as f64) as u64;
                        dens.add(k, s.count.get(), area, None);
                    }
                }
                self.stats.tiles_summarised += 1;
                texts_only = true;
            } else if by_grid && let Some(grids) = idx.tile_coverage(id, n)? {
                let bounds = coverage::grid_bounds(&loose);
                // Delivered whole, as a grid, where the placement keeps it square to the axes;
                // otherwise as one density per covered cell.
                match coverage_grid_of(q, &grids, sums, &bounds, t, pool)? {
                    Some(Some(grid)) => self.push_grid(grid),
                    Some(None) => {}
                    None => self.coverage_densities(&grids, sums, &bounds, t, pool)?,
                }
                self.stats.tiles_from_coverage += 1;
                texts_only = true;
            } else if min_feature > 0 && px > 0.0 && self.fine_grids(id, n, sums, t, px * reach)? {
                self.stats.tiles_from_fine_coverage += 1;
                texts_only = true;
            }
            if texts_only && !wants_texts {
                continue;
            }
            self.decode_part(id, part, t, cr, min_feature, &mut dens, texts_only)?;
            if self.stopped {
                return Ok(());
            }
        }
        self.push_dens(dens);
        self.flush_shapes();
        Ok(())
    }

    /// One [`Density`] per covered cell of each allowed layer's grid, `pool` cells square pooled
    /// into one (`pool` divides the grid's side). A layer's shape count is shared out over its
    /// cells in proportion to their coverage, so the counts add up to the tile's.
    fn coverage_densities(
        &mut self,
        grids: &[u8],
        sums: &[TileSummaryRecord],
        bounds: &Rect,
        t: &Transform,
        pool: usize,
    ) -> Res<()> {
        let q = self.q;
        coverage_density_items(q, grids, sums, bounds, t, pool, &mut |d| {
            self.dens.push(d);
            if self.dens.len() >= self.batch() {
                let v = std::mem::take(&mut self.dens);
                self.send(QueryEvent::Densities(v));
            }
        })
    }

    /// Draws a tile part from its fine grids when it has them, they are oriented and their cells
    /// are no bigger than `reach` output units, as [`CoverageGrid`]s with neighbouring cells
    /// pooled while the result stays within `reach`. `false` when the part is not drawn this way.
    fn fine_grids(
        &mut self,
        id: CellId,
        n: usize,
        sums: &[TileSummaryRecord],
        t: &Transform,
        reach: f64,
    ) -> Res<bool> {
        let q = self.q;
        let Some(orient) = Orient::of(t) else {
            return Ok(false);
        };
        // The box the grids span is in the blob's head: when its cells are over the reach the
        // blob is not inflated just to be turned down.
        let Some(span) = self.idx.tile_fine_box(id, n)? else {
            return Ok(false);
        };
        let Some(wide) = t.apply_rect(&span) else {
            return Ok(false);
        };
        if wide.max_side() as f64 / FINE_GRID as f64 > reach {
            return Ok(false);
        }
        let Some(fine) = self.idx.tile_fine_coverage(id, n)? else {
            return Ok(false);
        };
        let Some(out) = t.apply_rect(&fine.bounds) else {
            return Ok(false);
        };
        let cell = out.max_side() as f64 / FINE_GRID as f64;
        if cell > reach {
            return Ok(false);
        }
        let pool = [8usize, 4, 2]
            .into_iter()
            .find(|&f| cell * f as f64 <= reach)
            .unwrap_or(1);
        let side = FINE_GRID / pool;
        let mut layers = Vec::new();
        for (grid, s) in fine.layers.iter().zip(sums) {
            let key = LayerKey {
                layer: s.layer.get(),
                datatype: s.datatype.get(),
            };
            if !q.layers.allows(key) {
                continue;
            }
            // The cells of `pool` squared, averaged, as a byte; a pool with any coverage is not 0.
            let top = u32::from(coverage::FINE_TOP) * (pool * pool) as u32;
            let mut sum = vec![0u32; side * side];
            for (i, &v) in grid.iter().enumerate() {
                sum[i / FINE_GRID / pool * side + i % FINE_GRID / pool] += u32::from(v);
            }
            let cells: Box<[u8]> = sum
                .iter()
                .map(|&v| match v {
                    0 => 0,
                    v => ((v * 255 + top / 2) / top).clamp(1, 255) as u8,
                })
                .collect();
            layers.push(GridLayer {
                key: Some(key),
                cells,
                top: 255,
                count: s.count.get(),
            });
        }
        if !layers.is_empty() {
            self.push_grid(CoverageGrid {
                bbox: out,
                side: side as u32,
                orient,
                layers: layers.into(),
            });
        }
        Ok(true)
    }

    #[allow(clippy::too_many_arguments)]
    fn decode_part(
        &mut self,
        id: CellId,
        part: &TileRecord,
        t: &Transform,
        cr: Option<&Rect>,
        min_feature: u64,
        dens: &mut Dens,
        texts_only: bool,
    ) -> Res<()> {
        let idx = self.idx;
        let data = idx.tile_data(part)?;
        self.stats.tiles_read += 1;
        self.stats.tile_bytes += u64::from(part.raw_len.get());
        let _live = TileGuard::new();
        let mut failure: Option<IndexError> = None;
        // A part says what it takes; one that passes `block_bytes` is decoded within that, up to
        // `lone_bytes`. The decode charges the real size either way.
        let budget = if part.footprint() > self.opts.block_bytes {
            part.footprint()
                .min(self.opts.lone_bytes)
                .max(self.opts.block_bytes)
        } else {
            self.opts.block_bytes
        };
        decode_tile_within(
            data,
            part.raw_len.get(),
            part.crc32.get(),
            budget,
            &|s| {
                // A query without texts never looks at a string, so it does not copy one.
                if self.q.texts {
                    string_within(idx, s, budget)
                } else {
                    Ok(String::new())
                }
            },
            &mut |e| {
                let r = match e {
                    TileEntry::Shape(s) if !texts_only => {
                        self.shape(s, t, cr, min_feature, dens, id)
                    }
                    TileEntry::Shape(_) => Ok(()),
                    TileEntry::Text(tx) => self.text(tx, t, cr, id),
                };
                if let Err(e) = r {
                    failure = Some(e);
                    return Control::Stop;
                }
                if self.stopped {
                    Control::Stop
                } else {
                    Control::Continue
                }
            },
        )?;
        failure.map_or(Ok(()), Err)
    }

    // Instances.

    /// Counts the ghost instances of a cell visit.
    fn count_ghosts(&mut self, id: CellId, rec: &CellRecord) -> Res<()> {
        let idx = self.idx;
        let total = rec.block_count.get();
        let leaves = total.saturating_sub(rec.ghost_block_count.get());
        if leaves < total {
            // The count is a property of the cell; decode its ghost blocks once per query.
            let n = match self.ghosts.get(&id.0) {
                Some(&n) => n,
                None => {
                    let mut n = 0u64;
                    for k in leaves..total {
                        self.stats.blocks_inflated += 1;
                        let budget = self.opts.block_bytes;
                        idx.instance_block_within(id, k, budget, &mut |_| {
                            n += 1;
                            Control::Continue
                        })?;
                    }
                    self.ghosts.insert(id.0, n);
                    n
                }
            };
            self.stats.ghost_instances += n;
        }
        Ok(())
    }

    /// Counts the ghost instances of a cell visit and picks the leaf blocks to read. With cells
    /// left out, a leaf is picked by the box of the placements it still holds: the stored boxes
    /// hold those, so the search by them finds every leaf that box meets and some it does not.
    fn leaf_blocks(
        &mut self,
        id: CellId,
        rec: &CellRecord,
        cr: Option<&Rect>,
    ) -> Res<Box<dyn Iterator<Item = u32>>> {
        let idx = self.idx;
        self.count_ghosts(id, rec)?;
        let total = rec.block_count.get();
        let leaves = total.saturating_sub(rec.ghost_block_count.get());
        if leaves == 0 {
            return Ok(Box::new(std::iter::empty()));
        }
        // Leaf `k` of the tree is node `k`; a leaf left with nothing, or nothing in the region,
        // is not read.
        let left = self.ctx.hidden.and_then(|h| h.tree(id));
        let meets = move |k: u32, cr: Option<&Rect>| {
            left.is_none_or(|t| {
                t.rects
                    .get(k as usize)
                    .copied()
                    .flatten()
                    .is_some_and(|r| cr.is_none_or(|cr| r.intersects(cr)))
            })
        };
        let Some(cr) = cr.filter(|_| leaves > 1) else {
            if left.is_none() {
                return Ok(Box::new(0..leaves));
            }
            let found: Vec<u32> = (0..leaves).filter(|&k| meets(k, cr)).collect();
            return Ok(Box::new(found.into_iter()));
        };
        let nodes = idx.instance_tree(id)?;
        let items = idx.instance_item_count(id)?;
        let mut found = Vec::new();
        rtree::search(nodes, items, cr, &mut |leaf, _| {
            if meets(leaf, Some(cr)) {
                found.push(leaf);
            }
            Control::Continue
        })?;
        if found.iter().any(|&k| k >= leaves) {
            return Err(IndexError::Corrupt {
                what: "R-tree leaf past the leaf blocks",
                offset: 0,
            });
        }
        Ok(Box::new(found.into_iter()))
    }

    /// Decodes block `k` of a cell within `block_bytes` and what `held_bytes` leaves of the blocks
    /// held, and holds it while [`each_instance`](Self::each_instance) walks it. Returns the instances and what
    /// they are charged. Out of line so that the decode's locals are not in the frame of
    /// `each_instance`, which every level of a walk leaves on the stack.
    #[inline(never)]
    fn block(&mut self, id: CellId, k: u32) -> Res<(Vec<Instance>, u64)> {
        let mut bytes = 0u64;
        self.stats.blocks_inflated += 1;
        // `held_bytes` is for what the block decodes to; its inflated bytes (at most
        // `BLOCK_SPLIT_RAW` for a block the writer made) are only there while it is decoded.
        let budget = self.opts.block_bytes.min(
            self.opts
                .held_bytes
                .saturating_sub(self.held)
                .saturating_add(BLOCK_SPLIT_RAW),
        );
        // Room for the instances at once, so that what is held is what is charged (the count is
        // the index's word, and the decode refuses a block that holds more than the budget).
        let count = self.idx.instance_block_len(id, k)? as usize;
        let mut v = Vec::with_capacity(count.min(budget as usize / size_of::<Instance>()));
        self.idx.instance_block_within(id, k, budget, &mut |i| {
            bytes += decoded_size(&i);
            v.push(i);
            Control::Continue
        })?;
        // What it decoded to, held with the blocks above, must fit `held_bytes`.
        if self.held.saturating_add(bytes) > self.opts.held_bytes {
            return Err(IndexError::BudgetExceeded {
                what: "instance blocks held by a walk",
            });
        }
        self.held += bytes;
        Ok((v, bytes))
    }

    /// Hands each instance of block `k` to `each` while the block is held; `each` says whether to
    /// go on. Returns `false` when it stopped.
    fn each_instance(
        &mut self,
        id: CellId,
        k: u32,
        each: &mut dyn FnMut(&mut Self, Instance) -> Res<bool>,
    ) -> Res<bool> {
        if self.check_cancel() {
            return Ok(false);
        }
        let (instances, bytes) = self.block(id, k)?;
        let mut left = bytes;
        let mut go = Ok(true);
        for inst in instances {
            let size = decoded_size(&inst);
            go = each(self, inst);
            // The instance, with its offsets, is gone once `each` returns.
            self.held -= size;
            left -= size;
            if !matches!(go, Ok(true)) {
                break;
            }
        }
        self.held -= left;
        go
    }

    /// The box of one placement of the child, and of the whole repetition, in the parent's
    /// coordinates.
    fn instance_boxes(&self, parent: CellId, inst: &Instance) -> Res<(Rect, Rect)> {
        let child = self.bbox(inst.child, self.idx.cell_record(inst.child)?);
        let base = match child {
            Some(b) => inst.placement.transform(Point::new(0, 0)).apply_rect(&b),
            None => Some(Rect {
                min: inst.placement.at,
                max: inst.placement.at,
            }),
        };
        let exp = base.and_then(|b| rep_bbox(&b, inst.rep.as_ref()));
        match (base, exp) {
            (Some(b), Some(e)) => Ok((b, e)),
            _ => Err(self.overflow(parent)),
        }
    }

    /// Walks a cell. The box being put together from the pieces of a repetition (see [`Merge`])
    /// belongs to one cell's walk of its instances, so it ends where a walk starts or ends.
    fn visit(&mut self, id: CellId, t: &Transform, level: u32) -> Res<()> {
        self.merge = None;
        let done = self.visit_cell(id, t, level);
        self.merge = None;
        done
    }

    fn visit_cell(&mut self, id: CellId, t: &Transform, level: u32) -> Res<()> {
        // A look at the flag for every cell entered, besides the ones in the loops, so that a
        // repetition of cells that each send an event stops within one of them.
        if self.check_cancel() {
            return Ok(());
        }
        self.deepest = self.deepest.max(level);
        let idx = self.idx;
        let q = self.q;
        let rec = idx.cell_record(id)?;
        if rec.flags.get() & CELL_GHOST != 0 {
            return Ok(());
        }
        let (cr, er) = match q.region.as_ref().and_then(|r| cell_region_of(t, r)) {
            Some((wide, exact)) => (Some(wide), Some(exact)),
            None => (None, None),
        };
        if let (Some(cr), Some(b)) = (&cr, self.bbox(id, rec))
            && !b.intersects(cr)
        {
            return Ok(());
        }
        let inside = self.side() == Some(Side::Inside);
        if inside && self.on_path.is_none() {
            // A chain that does not start at the top names no copy, and inside it is nothing.
            return Ok(());
        }
        let outer = std::mem::replace(&mut self.exact, er);
        self.chain.push(id);
        if !(inside && self.above_copy()) {
            self.own(id, rec, t, cr.as_ref(), q.min_feature)?;
        }
        if q.min_feature > 0 && self.opts.lod_node_px > 0 && !self.above_copy() {
            self.visit_tree(id, rec, t, level, cr.as_ref(), er)?;
        } else if !self.visit_blocks(id, rec, t, level, cr.as_ref(), er)? {
            return Ok(());
        }
        self.chain.pop();
        self.exact = outer;
        Ok(())
    }

    /// A cell's instances block by block, without the level of detail's tree. Returns `false`
    /// when the walk stopped. Out of line, as [`visit_tree`](Self::visit_tree) is, so that each
    /// keeps its locals out of [`visit`](Self::visit)'s frame when the other is the one walked.
    #[inline(never)]
    fn visit_blocks(
        &mut self,
        id: CellId,
        rec: &CellRecord,
        t: &Transform,
        level: u32,
        cr: Option<&Rect>,
        er: Option<Rect>,
    ) -> Res<bool> {
        for k in self.leaf_blocks(id, rec, cr)? {
            let go = self.each_instance(id, k, &mut |w, inst| {
                w.instance(id, &inst, t, level, cr)?;
                w.exact = er;
                Ok(!w.stopped)
            })?;
            if !go {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// A cell's instances by its R-tree: a node that is a few pixels across and inside the region
    /// is one summary, and only nodes bigger than that, or cut by the region, are walked down to
    /// their blocks. Out of line, so that a walk without the level of detail does not carry its
    /// locals in [`visit`](Self::visit)'s frame at every level.
    #[inline(never)]
    fn visit_tree(
        &mut self,
        id: CellId,
        rec: &CellRecord,
        t: &Transform,
        level: u32,
        cr: Option<&Rect>,
        er: Option<Rect>,
    ) -> Res<()> {
        let idx = self.idx;
        self.count_ghosts(id, rec)?;
        let leaves = rec
            .block_count
            .get()
            .saturating_sub(rec.ghost_block_count.get());
        if leaves == 0 {
            return Ok(());
        }
        let nodes = idx.instance_tree(id)?;
        // The stored summaries count every placement; with cells left out, those that place one
        // are summarised without them.
        let left = self.ctx.hidden.and_then(|h| h.tree(id));
        let sums = match left {
            Some(t) => &t.sums,
            None => idx.node_summaries(id)?,
        };
        // A tree of one node has no summaries: its block is read.
        let summarise = !sums.is_empty();
        let items = idx.instance_item_count(id)?;
        let reach = u128::from(self.opts.lod_node_px) * u128::from(self.q.min_feature);
        let region = self.q.region;
        let scale = t.magnification * t.magnification;
        rtree::walk(nodes, items, &mut |at, node| {
            if self.stopped {
                return Ok(Step::Stop);
            }
            // With cells left out, a node's box is that of the placements it still holds.
            let rect = match left.map(|t| t.rects.get(at as usize).copied().flatten()) {
                Some(Some(r)) => r,
                Some(None) => return Ok(Step::Skip),
                None => node.rect(),
            };
            if cr.is_some_and(|cr| !rect.intersects(cr)) {
                return Ok(Step::Skip);
            }
            if summarise
                && let Some(out) = t.apply_rect(&rect)
                && u128::from(out.max_side()) <= reach
                && region.is_none_or(|r| contains_rect(&r, &out))
            {
                self.summarise_node(id, sums, at, &out, scale)?;
                return Ok(Step::Skip);
            }
            if !node.is_leaf() {
                return Ok(Step::Descend);
            }
            // Leaf `k` of the tree is block `k`.
            if at >= leaves {
                return Err(IndexError::Corrupt {
                    what: "R-tree leaf past the leaf blocks",
                    offset: 0,
                });
            }
            let go = self.each_instance(id, at, &mut |w, inst| {
                w.instance(id, &inst, t, level, cr)?;
                w.exact = er;
                Ok(!w.stopped)
            })?;
            Ok(if go { Step::Skip } else { Step::Stop })
        })?;
        Ok(())
    }

    /// Reports the placements under tree node `at` of `parent` as one box.
    fn summarise_node(
        &mut self,
        parent: CellId,
        sums: &[NodeSummaryRecord],
        at: u32,
        out: &Rect,
        scale: f64,
    ) -> Res<()> {
        let s = sums.get(at as usize).ok_or(IndexError::Corrupt {
            what: "node summaries outside their section",
            offset: 0,
        })?;
        let count = s.placements.get();
        if count == 0 {
            return Ok(());
        }
        let bbox = match &self.q.region {
            Some(r) => match out.intersection(r) {
                Some(b) => b,
                None => return Ok(()),
            },
            None => *out,
        };
        let area = (s.area.get() as f64 * scale).min(u64::MAX as f64) as u64;
        self.stats.nodes_summarised += 1;
        self.boxes.push(CellBox {
            cell: parent,
            bbox,
            count,
            area: Some(area),
            child_area: 0,
            cut: Cut::Detail,
        });
        if self.boxes.len() >= self.batch() {
            self.merge = None;
            let v = std::mem::take(&mut self.boxes);
            self.send(QueryEvent::CellBoxes(v));
        }
        Ok(())
    }

    /// Inlined, with [`placed`](Self::placed), into the closures that hand it each instance, so
    /// that a level of a walk leaves one frame on the stack for the three, not three.
    #[inline(always)]
    fn instance(
        &mut self,
        parent: CellId,
        inst: &Instance,
        t: &Transform,
        level: u32,
        cr: Option<&Rect>,
    ) -> Res<()> {
        let child = self.idx.cell_record(inst.child)?;
        if child.flags.get() & CELL_GHOST != 0 {
            self.stats.ghost_instances += 1;
            return Ok(());
        }
        if self.ctx.hidden.is_some_and(|h| h.leaves_out(inst.child)) {
            return Ok(());
        }
        // The step of the chain this placement is, when the cell walked is on the chain and the
        // copy the step names, which is in this repetition, has not been found yet.
        let step = self
            .on_path
            .filter(|&k| k == self.named)
            .and_then(|k| Some((k, self.ctx.context?.0.get(k)?)))
            .filter(|(_, s)| {
                s.parent == parent && s.cell == inst.child && s.placement == inst.placement
            })
            .and_then(|(k, s)| {
                Some((
                    k,
                    s.copy,
                    crate::pick::copy_offset(inst.rep.as_ref(), s.copy)?,
                ))
            });
        if let Some((k, copy, at)) = step {
            return self.on_chain(parent, inst, t, level, cr, k, copy, at);
        }
        if self.above_copy() && self.side() == Some(Side::Inside) {
            // Inside the copy alone: a placement beside the chain is not walked.
            return Ok(());
        }
        self.placed(parent, inst, t, level, cr)
    }

    /// A placement of `parent` that is no step of the chain: its copies drawn, summarised or
    /// walked as the level of detail has them. What this holds stays on the stack at every level
    /// of a descent, so it is only the loop over the copies: what decides whether there is a
    /// descent at all is in [`descent`](Self::descent), whose frame is gone before the walk goes
    /// down.
    #[inline(always)]
    fn placed(
        &mut self,
        parent: CellId,
        inst: &Instance,
        t: &Transform,
        level: u32,
        cr: Option<&Rect>,
    ) -> Res<()> {
        let Some(base) = self.descent(parent, inst, t, level, cr)? else {
            return Ok(());
        };
        let mut offsets =
            Offsets::new(&base, inst.rep.as_ref(), cr, self.budget()).with_cancel(self.ctx.cancel);
        let outer = self.on_path;
        // Below the copy looked into everything is inside it; anywhere else, off the chain.
        let last = self.ctx.context.map_or(0, |(s, _)| s.len());
        let below = (outer == Some(last)).then_some(last);
        for off in offsets.by_ref() {
            self.stats.instances_visited += 1;
            let ct = inst.placement.transform(off).then(t);
            self.on_path = below;
            let walked = self.visit(inst.child, &ct, level + 1);
            self.on_path = outer;
            walked?;
            if self.stopped {
                break;
            }
        }
        self.on_path = outer;
        self.end_offsets(&offsets)
    }

    /// Whether the copies of `inst` are walked, with the box of one copy when they are; when they
    /// are not, they have been left out, boxed or drawn from a raster here.
    #[inline(never)]
    fn descent(
        &mut self,
        parent: CellId,
        inst: &Instance,
        t: &Transform,
        level: u32,
        cr: Option<&Rect>,
    ) -> Res<Option<Rect>> {
        let idx = self.idx;
        let q = self.q;
        let child = idx.cell_record(inst.child)?;
        let (base, exp) = self.instance_boxes(parent, inst)?;
        // Only the piece straight after another of the same repetition joins its box.
        let carried = self.merge.take();
        if cr.is_some_and(|cr| !exp.intersects(cr)) {
            // It adds nothing, but the repetition's box reaches as far as it does.
            if let Some(mut m) = carried
                && inst.continues
                && matches!(inst.rep, Some(Rep::Explicit(_)))
                && m.child == inst.child
                && m.placement == inst.placement
                && let Some(out) = t.apply_rect(&exp)
            {
                m.hull = m.hull.union(&out);
                self.merge = Some(m);
            }
            return Ok(None);
        }
        let boundary = level >= q.depth;
        let child_box = self.bbox(inst.child, child);
        let has_geometry = child_box.is_some();
        let reach = u128::from(self.opts.lod_instance_px.max(1)) * u128::from(q.min_feature);
        let small = q.min_feature > 0
            && t.apply_rect(&base)
                .is_some_and(|b| u128::from(b.max_side()) < reach);
        if !boundary && !has_geometry {
            return Ok(None);
        }
        if boundary || small {
            let child_area = child_box.map_or(0, |r| r.area());
            // The depth is the user's own choice, so it is the reason worth telling them: a zoom
            // will not open this box, a key press will. A built index has no cycle to walk and
            // nothing left unread, so the other two reasons belong to the skeleton alone.
            let cut = if boundary { Cut::Depth } else { Cut::Detail };
            self.boxed(parent, inst, t, (&base, &exp), carried, cut, child_area)?;
            return Ok(None);
        }
        let limit = self.opts.max_depth.min(MAX_WALK_DEPTH).min(self.cap);
        if level + 1 > limit {
            return Err(IndexError::DepthExceeded { limit });
        }
        if self.chain.contains(&inst.child) {
            return Err(IndexError::CycleDetected(self.name_of(inst.child)));
        }
        if self.rastered(inst, t, level, cr, &base, limit)? {
            return Ok(None);
        }
        if self.descent_is_empty(inst.child, level)? {
            return Ok(None);
        }
        Ok(Some(base))
    }

    /// Whether walking down into `child`, placed in a cell at `level`, can deliver nothing: the
    /// query keeps only some layers, nothing under `child` is on them, and nothing under it is
    /// boxed instead of walked (no depth limit reached below it, no level of detail). The
    /// copies of such a placement are not walked, so a query for the few layers a design keeps
    /// near its top (its labels, say) reads the cells that hold them and not every placement of
    /// every cell below; without this a flat query over the whole depth visits every copy of
    /// every cell and decodes each one's instance blocks again on every visit.
    fn descent_is_empty(&mut self, child: CellId, level: u32) -> Res<bool> {
        if self.q.min_feature > 0 || !matches!(self.q.layers, LayerFilter::Only(_)) {
            return Ok(false);
        }
        let below = self.idx.cell(child)?.depth_below;
        if below > 0 && level.saturating_add(below) >= self.q.depth {
            return Ok(false);
        }
        Ok(!self.holds_wanted(child)?)
    }

    /// Whether `id` or a cell under it holds a shape or a text on a layer the query delivers, by
    /// the stored layer and child counts: no block is read. Remembered for the walk, so each cell
    /// is worked out once; the cells are taken children first by an explicit stack, and a child
    /// not shallower than its parent is `Corrupt`, so the walk ends.
    fn holds_wanted(&mut self, id: CellId) -> Res<bool> {
        if let Some(&known) = self.wanted.get(&id) {
            return Ok(known);
        }
        let (idx, q) = (self.idx, self.q);
        let own = |c: CellId| -> Res<bool> {
            Ok(idx
                .layer_counts(c)?
                .iter()
                .any(|e| (q.texts || !e.text) && q.layers.allows(e.key)))
        };
        let mut stack = vec![(id, false)];
        while let Some((c, children_done)) = stack.pop() {
            if self.wanted.contains_key(&c) {
                continue;
            }
            let info = idx.cell(c)?;
            if info.ghost {
                self.wanted.insert(c, false);
                continue;
            }
            let children = idx.child_counts(c)?;
            if children_done {
                let any = children
                    .iter()
                    .any(|(k, _)| self.wanted.get(k) == Some(&true));
                self.wanted.insert(c, any);
                continue;
            }
            if own(c)? {
                self.wanted.insert(c, true);
                continue;
            }
            stack.push((c, true));
            for (k, _) in children {
                if self.wanted.contains_key(&k) {
                    continue;
                }
                let child = idx.cell(k)?;
                if !child.ghost && child.depth_below >= info.depth_below {
                    return Err(IndexError::Corrupt {
                        what: "child counts disagree with the cell depths",
                        offset: 0,
                    });
                }
                stack.push((k, false));
            }
        }
        Ok(self.wanted.get(&id) == Some(&true))
    }

    /// The copies of `inst` as one box (or a piece of the box of a repetition cut up), cut at the
    /// depth limit or too small to walk. Kept out of [`placed`](Self::placed) so that the frame
    /// a descent leaves on the stack at every level does not hold it: the depth a query may walk
    /// is only safe on a small stack while that frame stays small.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn boxed(
        &mut self,
        parent: CellId,
        inst: &Instance,
        t: &Transform,
        (base, exp): (&Rect, &Rect),
        carried: Option<Merge>,
        cut: Cut,
        child_area: u128,
    ) -> Res<()> {
        let out = t.apply_rect(exp).ok_or_else(|| self.overflow(parent))?;
        // The next piece of the same repetition joins the box of the last.
        let explicit = matches!(inst.rep, Some(Rep::Explicit(_)));
        let joined = carried.filter(|m| {
            explicit && inst.continues && m.child == inst.child && m.placement == inst.placement
        });
        let hull = joined.as_ref().map_or(out, |m| m.hull.union(&out));
        let at = joined.as_ref().and_then(|m| m.at);
        self.merge = explicit.then_some(Merge {
            child: inst.child,
            placement: inst.placement,
            hull,
            at,
        });
        let bbox = match &self.q.region {
            Some(r) => match hull.intersection(r) {
                Some(b) => b,
                None => return Ok(()),
            },
            None => hull,
        };
        let (count, tested, exceeded) =
            count_offsets(base, inst.rep.as_ref(), self.exact.as_ref(), self.budget());
        self.spend(tested, exceeded)?;
        if count > 0 {
            self.stats.instances_summarised += u64::from(cut == Cut::Detail);
            match at.filter(|&i| i < self.boxes.len()) {
                Some(i) => {
                    self.boxes[i].bbox = bbox;
                    self.boxes[i].count += count;
                }
                None => {
                    self.boxes.push(CellBox {
                        cell: inst.child,
                        bbox,
                        count,
                        area: None,
                        child_area,
                        cut,
                    });
                    if let Some(m) = self.merge.as_mut() {
                        m.at = Some(self.boxes.len() - 1);
                    }
                    if self.boxes.len() >= self.batch() {
                        self.merge = None;
                        let v = std::mem::take(&mut self.boxes);
                        self.send(QueryEvent::CellBoxes(v));
                    }
                }
            }
        }
        Ok(())
    }

    /// The copies of `inst` drawn from a raster of its cell, when one is to be had: whether they
    /// were, or the query was cancelled while it was built. Kept out of
    /// [`placed`](Self::placed) for the same reason as [`boxed`](Self::boxed).
    #[inline(never)]
    fn rastered(
        &mut self,
        inst: &Instance,
        t: &Transform,
        level: u32,
        cr: Option<&Rect>,
        base: &Rect,
        limit: u32,
    ) -> Res<bool> {
        let raster = if let Some(res) = self.raster_res(base, t)
            && let Some(orient) = Orient::of(&inst.placement.transform(Point::new(0, 0)).then(t))
        {
            self.cell_raster(inst.child, res, limit.saturating_sub(level + 1), limit)?
                .map(|r| (r, orient))
        } else {
            None
        };
        if self.stopped {
            // Cancelled while the raster was being built, which is then not kept.
            return Ok(true);
        }
        if let Some((raster, orient)) = raster {
            // A raster stands for the whole subtree, so the walk's depth limit applies to it as it
            // would to a descent, on every use: whether it was built a moment ago or is cached.
            // (A raster is built at depth 0 whatever the level, so what it reached is a property
            // of the cell; the check follows the build because that is what finds it out.)
            if level.saturating_add(1).saturating_add(raster.depth) > limit {
                return Err(IndexError::DepthExceeded { limit });
            }
            let mut offsets = Offsets::new(base, inst.rep.as_ref(), cr, self.budget())
                .with_cancel(self.ctx.cancel);
            for off in offsets.by_ref() {
                let ct = inst.placement.transform(off).then(t);
                self.stats.instances_from_cell_raster += 1;
                self.place_raster(&raster, &ct, orient);
                if self.stopped {
                    break;
                }
            }
            self.end_offsets(&offsets)?;
            return Ok(true);
        }
        Ok(false)
    }

    /// Step `k` of the chain, copy `copy` of `inst` at offset `at`: around the copy, every other
    /// copy of the repetition is drawn as any placement is, in pieces of the repetition that leave
    /// the copy out, so they are still summarised and rastered; the copy itself is walked on its
    /// own, as the next step of the chain, unless it is the one looked into, which around it is
    /// left out. Inside it, only the copy is walked. The depth limit never cuts a step: the copy
    /// is walked down to past it, and the limit boxes the other copies and what is past it inside.
    /// Out of line, as [`descent`](Self::descent) is: inlined, it made the frame of
    /// [`instance`](Self::instance), which every level of every walk leaves on the stack, hold
    /// its locals too.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn on_chain(
        &mut self,
        parent: CellId,
        inst: &Instance,
        t: &Transform,
        level: u32,
        cr: Option<&Rect>,
        k: usize,
        copy: RepCopy,
        at: Point,
    ) -> Res<()> {
        let inside = self.side() == Some(Side::Inside);
        self.named = k + 1;
        if !inside {
            for rest in others(inst, copy).ok_or_else(|| self.overflow(parent))? {
                self.placed(parent, &rest, t, level, cr)?;
                if self.stopped {
                    return Ok(());
                }
            }
        }
        let last = self.ctx.context.map_or(0, |(s, _)| s.len());
        if k + 1 == last && !inside {
            return Ok(());
        }
        let limit = self.opts.max_depth.min(MAX_WALK_DEPTH).min(self.cap);
        if level + 1 > limit {
            return Err(IndexError::DepthExceeded { limit });
        }
        if self.chain.contains(&inst.child) {
            return Err(IndexError::CycleDetected(self.name_of(inst.child)));
        }
        self.merge = None;
        self.stats.instances_visited += 1;
        let ct = inst.placement.transform(at).then(t);
        let outer = self.on_path.replace(k + 1);
        let walked = self.visit(inst.child, &ct, level + 1);
        self.on_path = outer;
        walked
    }

    /// The side of the view's context this query answers with, if it has one.
    fn side(&self) -> Option<Side> {
        self.ctx.context.map(|(_, side)| side)
    }

    /// Whether the cell being walked is on the chain above the copy the context names: neither
    /// summarised whole nor, inside it, drawn itself.
    fn above_copy(&self) -> bool {
        match (self.on_path, self.ctx.context) {
            (Some(k), Some((path, _))) => k < path.len(),
            _ => false,
        }
    }

    /// What the shared cache keeps the raster of `id` under besides the index and options: the
    /// hidden cells, when they change it ([`HiddenCells::raster_key`]).
    fn raster_key(&self, id: CellId) -> u64 {
        self.ctx.hidden.map_or(0, |h| h.raster_key(id))
    }

    // Cell rasters.

    /// The cells to a side that the raster of a child stands at, when the child's single
    /// placement has the box `base` (in the parent's coordinates) and is shown at a size where
    /// its raster stands in for it; `None` when it is not. A placement drawn at `p` pixels shows
    /// a raster at about `p / lod_instance_px` cells, so that is as fine as the raster is built,
    /// rounded up to a power of two from `RASTER_MIN_SIDE` to `RASTER_SIDE`. The raster's own
    /// query therefore summarises a cell inside it at about `lod_instance_px` of its own cells, which
    /// is about twice `lod_instance_px` screen pixels (a cell of 2 to 4 pixels inside a raster is a
    /// box without layers where a descent would have kept its layers); building at one cell to a
    /// pixel kept those layers but made the whole-die view of thousands of cells slower than the
    /// 1024 px one (measured on a 3 GB file of 832 tiled cells: 0.81 s at 256 px against 0.66 s
    /// at 1024 px, where this rule takes 0.24 s). A pure function of the placement and the query,
    /// so whatever one query builds another builds again.
    fn raster_res(&self, base: &Rect, t: &Transform) -> Option<usize> {
        let q = self.q;
        let reach = u128::from(self.opts.lod_raster_px) * u128::from(q.min_feature);
        if !(q.min_feature > 0
            && self.opts.lod_raster_px > 0
            && !q.texts
            && q.depth == u32::MAX
            && q.form == ResultForm::Flat
            && self.nesting == 0)
        {
            return None;
        }
        let side = u128::from(t.apply_rect(base)?.max_side());
        if side >= reach {
            return None;
        }
        let px = side.div_ceil(u128::from(q.min_feature));
        let cells = px.div_ceil(u128::from(self.opts.lod_instance_px.max(1)));
        // `side < reach` keeps this at `lod_raster_px` pixels or fewer.
        Some((cells.next_power_of_two() as usize).clamp(RASTER_MIN_SIDE, RASTER_SIDE))
    }

    /// The raster of a cell, built by a query of the cell on its own at `res` cells to its longest
    /// side if it is not held yet (the level of detail it is read at, and what it is drawn from, is
    /// no finer than that). `None` for a cell too small to be worth it.
    fn cell_raster(
        &mut self,
        child: CellId,
        res: usize,
        room: u32,
        limit: u32,
    ) -> Res<Option<Arc<CellRaster>>> {
        if let Some(r) = self.rasters.get(child, res) {
            return Ok(Some(r));
        }
        if let (Some(shared), Some(ident)) = (self.ctx.cache, &self.raster_ident)
            && let Some(r) = shared.raster(
                ident,
                child,
                res.min(RASTER_SIDE) as u8,
                self.raster_key(child),
            )
        {
            self.stats.shared_cache_hits += 1;
            self.rasters.insert(child, res, Arc::clone(&r));
            return Ok(Some(r));
        }
        if self.refused.contains(&(child.0, res)) {
            return Ok(None);
        }
        if self.check_cancel() {
            return Ok(None);
        }
        let idx = self.idx;
        let hidden = self.ctx.hidden;
        let rec = idx.cell_record(child)?;
        let Some(bbox) = self.bbox(child, rec) else {
            return Ok(None);
        };
        if rec
            .shape_records
            .get()
            .saturating_add(rec.instance_count.get())
            < RASTER_MIN_RECORDS
        {
            return Ok(None);
        }
        let sub_q = Query {
            top: child,
            transform: Transform::IDENTITY,
            region: None,
            layers: LayerFilter::All,
            depth: u32::MAX,
            min_feature: bbox.max_side().div_ceil(res as u64).max(1),
            form: ResultForm::Flat,
            texts: false,
        };
        let mut builder = RasterBuilder::new(bbox, res);
        let mut failed = None;
        let mut sink = |e: QueryEvent| {
            match e {
                QueryEvent::Shapes(batch) => {
                    for w in batch.starts.windows(2) {
                        let points = &batch.points[w[0] as usize..w[1] as usize];
                        if let Some(r) = Rect::bounding(points.iter().copied()) {
                            let area = polygon_area(points);
                            builder.add_area(Some(batch.key), &r, area, 1);
                        }
                    }
                }
                QueryEvent::Densities(items) => {
                    for d in items {
                        builder.add_area(Some(d.key), &d.bbox, d.area as f64, d.count);
                    }
                }
                QueryEvent::CellBoxes(items) => {
                    for b in items {
                        let area = match b.area {
                            Some(a) => a as f64,
                            None => match idx.cell_record(b.cell) {
                                Ok(c) => {
                                    bbox_in(hidden, b.cell, c).map_or(0.0, |r| r.area() as f64)
                                        * b.count as f64
                                }
                                Err(e) => {
                                    failed = Some(e);
                                    0.0
                                }
                            },
                        };
                        builder.add_area(None, &b.bbox, area, b.count);
                    }
                }
                QueryEvent::Coverage(grids) => {
                    for g in &grids {
                        builder.add_grid(g);
                    }
                }
                // Not sent: the raster's query keeps no repetitions. Summed copy by copy all the
                // same, as its polygons would be.
                QueryEvent::Repeated(r) => r.for_each_copy(|points| {
                    if let Some(b) = Rect::bounding(points.iter().copied()) {
                        builder.add_area(Some(r.key), &b, polygon_area(points), 1);
                    }
                }),
                // A raster is a picture of where area is, to a pixel, so geometry rounded by half
                // a unit on its way in is below anything it could show.
                QueryEvent::Texts(_) | QueryEvent::Instances(_) | QueryEvent::Rounded(_) => {}
            }
            if failed.is_some() || builder.overflowed() {
                Control::Stop
            } else {
                Control::Continue
            }
        };
        #[cfg(test)]
        hooks::before_raster_build();
        // A raster sums polygons; it is built from them one by one.
        let sub_opts = QueryOptions {
            keep_repetitions: 0,
            ..*self.opts
        };
        let mut sub = Walker {
            idx,
            q: &sub_q,
            opts: &sub_opts,
            sink: &mut sink,
            // A raster is only built off the chain a view looks into, and it stands for the whole
            // cell wherever it is placed, so its query answers for the cell as it is: the shared
            // cache then holds one raster of the cell whatever side of a chain asked for it.
            ctx: QueryContext {
                context: None,
                ..self.ctx
            },
            cell_ident: self.cell_ident.clone(),
            raster_ident: self.raster_ident.clone(),
            stats: QueryStats::default(),
            stopped: false,
            chain: Vec::new(),
            shapes: BTreeMap::new(),
            kept: BTreeMap::new(),
            runs: 0,
            texts: Vec::new(),
            dens: Vec::new(),
            boxes: Vec::new(),
            hits: Vec::new(),
            rounds: Vec::new(),
            rounded_cells: HashSet::new(),
            cache: std::mem::replace(&mut self.cache, CellCache::new(0)),
            src: SourceReader::new(idx),
            exact: None,
            ghosts: std::mem::take(&mut self.ghosts),
            tested: self.tested,
            scratch: Vec::new(),
            grids: Vec::new(),
            rasters: std::mem::replace(&mut self.rasters, RasterCache::new(0)),
            refused: HashSet::new(),
            nesting: self.nesting + 1,
            deepest: 0,
            pending: 0,
            grid_bytes: 0,
            held: self.held,
            hit_bytes: 0,
            merge: None,
            cap: room,
            on_path: None,
            named: 0,
            wanted: HashMap::new(),
        };
        let result = sub
            .visit(child, &Transform::IDENTITY, 0)
            .map(|()| sub.flush_all());
        self.cache = sub.cache;
        self.ghosts = sub.ghosts;
        self.tested = sub.tested;
        self.rasters = sub.rasters;
        let sub_deepest = sub.deepest;
        let sub_stopped = sub.stopped;
        let s = sub.stats;
        // Past the room the outer walk has left the cell would be deeper than a walk may go: the
        // error names the outer limit, and nothing is kept (a raster that was built is the same
        // wherever it was, so a failure here is only about where it was asked for).
        if matches!(result, Err(IndexError::DepthExceeded { .. })) {
            return Err(IndexError::DepthExceeded { limit });
        }
        result?;
        if let Some(e) = failed {
            return Err(e);
        }
        if builder.overflowed() {
            self.refused.insert((child.0, res));
            return Ok(None);
        }
        if sub_stopped {
            // The sub-walk ended before it finished (only a cancel gets here, the sink stops it
            // for nothing else): what it has is partial, so it is kept nowhere (C1).
            self.cancel();
            return Ok(None);
        }
        let st = &mut self.stats;
        st.instances_visited += s.instances_visited;
        st.ghost_instances += s.ghost_instances;
        st.tiles_read += s.tiles_read;
        st.tile_bytes += s.tile_bytes;
        st.source_cells_read += s.source_cells_read;
        st.cache_hits += s.cache_hits;
        st.blocks_inflated += s.blocks_inflated;
        st.nodes_summarised += s.nodes_summarised;
        st.instances_summarised += s.instances_summarised;
        st.tiles_summarised += s.tiles_summarised;
        st.tiles_from_coverage += s.tiles_from_coverage;
        st.tiles_from_fine_coverage += s.tiles_from_fine_coverage;
        st.instances_from_cell_raster += s.instances_from_cell_raster;
        st.cell_rasters_built += s.cell_rasters_built + 1;
        let raster = Arc::new(builder.finish(sub_deepest));
        self.rasters.insert(child, res, Arc::clone(&raster));
        if let (Some(shared), Some(ident)) = (self.ctx.cache, &self.raster_ident) {
            let key = self.raster_key(child);
            shared.put_raster(ident, child, res.min(RASTER_SIDE) as u8, key, &raster);
        }
        Ok(Some(raster))
    }

    /// Delivers one placement of a cell's raster: the level with the biggest cells that are still
    /// no bigger than the instance threshold, in the placement's box.
    fn place_raster(&mut self, raster: &CellRaster, ct: &Transform, orient: Orient) {
        let q = self.q;
        let Some(out) = ct.apply_rect(&raster.bbox) else {
            return;
        };
        if q.region.is_some_and(|r| !out.intersects(&r)) {
            return;
        }
        let target = f64::from(self.opts.lod_instance_px.max(1)) * q.min_feature as f64;
        let level = CellRaster::level_for(raster.side, out.max_side() as f64, target);
        let layers = &q.layers;
        if let Some(grid) = raster.placement(level, out, orient, &|k| layers.allows(k)) {
            self.push_grid(grid);
        }
    }

    // The hierarchical form.

    fn hierarchical(&mut self) -> Res<()> {
        let idx = self.idx;
        let q = self.q;
        let top = q.top;
        let rec = idx.cell_record(top)?;
        if rec.flags.get() & CELL_GHOST != 0 {
            return Ok(());
        }
        let t = q.transform;
        let cr = q.region.as_ref().and_then(|r| cell_region_of(&t, r));
        let cr = cr.map(|(wide, _)| wide);
        self.own(top, rec, &t, cr.as_ref(), 0)?;
        let total = rec.block_count.get();
        let leaves = total.saturating_sub(rec.ghost_block_count.get());
        let mut blocks: Vec<u32> = self.leaf_blocks(top, rec, cr.as_ref())?.collect();
        // Ghost placements are listed too; their box is the point where they are placed.
        blocks.extend(leaves..total);
        for k in blocks {
            let go = self.each_instance(top, k, &mut |w, inst| {
                if w.ctx.hidden.is_some_and(|h| h.leaves_out(inst.child)) {
                    return Ok(true);
                }
                let (_, exp) = w.instance_boxes(top, &inst)?;
                let out = t.apply_rect(&exp).ok_or_else(|| w.overflow(top))?;
                if q.region.is_some_and(|r| !out.intersects(&r)) {
                    return Ok(true);
                }
                let hit_bytes = decoded_size(&inst);
                w.pending = w.pending.saturating_add(hit_bytes);
                w.hit_bytes = w.hit_bytes.saturating_add(hit_bytes);
                w.hits.push(InstanceHit {
                    cell: inst.child,
                    parent: top,
                    parent_transform: t,
                    placement: inst.placement,
                    rep: inst.rep,
                    bbox: out,
                });
                if w.hits.len() >= w.batch() || w.pending > PENDING_BYTES {
                    let v = std::mem::take(&mut w.hits);
                    // Only the hits go; polygons and texts still waiting stay counted.
                    w.pending = w.pending.saturating_sub(std::mem::take(&mut w.hit_bytes));
                    w.send(QueryEvent::Instances(v));
                }
                Ok(!w.stopped)
            })?;
            if !go {
                return Ok(());
            }
        }
        Ok(())
    }
}

/// The copies of `inst` but `copy`, as placements of the same cell: a grid as up to four grids
/// (the rows before the copy's, the copy's row before and after it, and the rows after), each
/// moved to its first copy; an explicit list without the first offset that is the copy's. `None`
/// when a piece's origin is past the coordinate range.
fn others(inst: &Instance, copy: RepCopy) -> Option<Vec<Instance>> {
    let piece = |rep: Rep, shift: (i128, i128)| -> Option<Instance> {
        let mut out = inst.clone();
        let x = i128::from(inst.placement.at.x) + shift.0;
        let y = i128::from(inst.placement.at.y) + shift.1;
        out.placement.at = Point::new(i64::try_from(x).ok()?, i64::try_from(y).ok()?);
        out.rep = Some(rep);
        Some(out)
    };
    let mut out = Vec::new();
    match (&inst.rep, copy) {
        (
            Some(Rep::Grid {
                cols,
                rows,
                col_step,
                row_step,
            }),
            RepCopy::Grid { col, row },
        ) => {
            let (cols, rows, cs, rs) = (*cols, *rows, *col_step, *row_step);
            let at = |c: u64, r: u64| {
                (
                    i128::from(c) * i128::from(cs.x) + i128::from(r) * i128::from(rs.x),
                    i128::from(c) * i128::from(cs.y) + i128::from(r) * i128::from(rs.y),
                )
            };
            let grid = |cols: u64, rows: u64| Rep::Grid {
                cols,
                rows,
                col_step: cs,
                row_step: rs,
            };
            if row > 0 {
                out.push(piece(grid(cols, row), at(0, 0))?);
            }
            if col > 0 {
                out.push(piece(grid(col, 1), at(0, row))?);
            }
            if col + 1 < cols {
                out.push(piece(grid(cols - col - 1, 1), at(col + 1, row))?);
            }
            if row + 1 < rows {
                out.push(piece(grid(cols, rows - row - 1), at(0, row + 1))?);
            }
        }
        (Some(Rep::Explicit(offsets)), RepCopy::Listed(o)) => {
            let mut rest = offsets.clone();
            if let Some(i) = rest.iter().position(|&p| p == o) {
                rest.remove(i);
            }
            if !rest.is_empty() {
                let mut one = inst.clone();
                one.rep = Some(Rep::Explicit(rest));
                out.push(one);
            }
        }
        _ => {}
    }
    Some(out)
}

impl LayerFilter {
    pub(crate) fn allows_any(&self, mut keys: impl Iterator<Item = LayerKey>) -> bool {
        match self {
            LayerFilter::All => true,
            LayerFilter::Only(_) => keys.any(|k| self.allows(k)),
        }
    }
}

impl Index {
    /// Answers `q`, delivering results to `sink` as they are found. `Control::Stop` ends the
    /// query early without an error and sets `stopped` in the statistics.
    pub fn query(
        &self,
        q: &Query,
        opts: &QueryOptions,
        sink: &mut dyn QuerySink,
    ) -> Result<QueryStats, IndexError> {
        self.query_with(q, opts, QueryContext::default(), sink)
    }

    /// [`query`](Self::query) with a [`QueryContext`]: rasters and decoded cells are looked for
    /// in `ctx.cache` before they are built, and kept there once built whole; and the query ends
    /// early, with `Ok` and `cancelled` set in the statistics, once `ctx.cancel` is cancelled.
    /// The answer a cache gives is the one without it; a cancelled query's events are a prefix of
    /// the full answer's and it leaves nothing partial in the cache.
    pub fn query_with(
        &self,
        q: &Query,
        opts: &QueryOptions,
        ctx: QueryContext<'_>,
        sink: &mut dyn QuerySink,
    ) -> Result<QueryStats, IndexError> {
        let (cell_ident, raster_ident) = match ctx.cache {
            Some(_) => (Some(Ident::cells(self)), Some(Ident::rasters(self, opts))),
            None => (None, None),
        };
        let mut w = Walker {
            idx: self,
            q,
            opts,
            sink,
            ctx,
            cell_ident,
            raster_ident,
            stats: QueryStats::default(),
            stopped: false,
            chain: Vec::new(),
            shapes: BTreeMap::new(),
            kept: BTreeMap::new(),
            runs: 0,
            texts: Vec::new(),
            dens: Vec::new(),
            boxes: Vec::new(),
            hits: Vec::new(),
            rounds: Vec::new(),
            rounded_cells: HashSet::new(),
            cache: CellCache::new(opts.cell_cache_bytes),
            src: SourceReader::new(self),
            exact: None,
            ghosts: HashMap::new(),
            tested: 0,
            scratch: Vec::new(),
            grids: Vec::new(),
            rasters: RasterCache::new(opts.raster_cache_bytes),
            refused: HashSet::new(),
            nesting: 0,
            deepest: 0,
            pending: 0,
            grid_bytes: 0,
            held: 0,
            hit_bytes: 0,
            merge: None,
            cap: u32::MAX,
            on_path: ctx
                .context
                .and_then(|(s, _)| s.first())
                .filter(|s| s.parent == q.top)
                .map(|_| 0),
            named: 0,
            wanted: HashMap::new(),
        };
        let result = w.run();
        let stats = w.stats;
        result.map(|()| stats)
    }

    /// One cell as stored, untransformed: its tiles in directory order (or one decode of its
    /// source bytes), then its instance blocks with each child named. At most one tile or block
    /// is held at a time.
    pub fn cell_content_stream(
        &self,
        id: CellId,
        sink: &mut dyn FnMut(CellItem<'_>) -> Control,
    ) -> Result<(), IndexError> {
        let rec = self.cell_record(id)?;
        let flags = rec.flags.get();
        if flags & CELL_GHOST != 0 {
            return Ok(());
        }
        let mut stopped = false;
        if flags & CELL_TILED != 0 {
            for part in self.tiles(id)? {
                let data = self.tile_data(part)?;
                let _live = TileGuard::new();
                decode_tile(
                    data,
                    part.raw_len.get(),
                    part.crc32.get(),
                    &|s| self.string(s).map(str::to_string),
                    &mut |e| {
                        let c = match e {
                            TileEntry::Shape(s) => sink(CellItem::Shape(s)),
                            TileEntry::Text(t) => sink(CellItem::Text(t)),
                        };
                        stopped = c == Control::Stop;
                        c
                    },
                )?;
                if stopped {
                    return Ok(());
                }
            }
        } else {
            let mut src = SourceReader::new(self);
            let read = src.read_cell(id, &mut |ev| {
                if stopped {
                    return Ok(());
                }
                let c = match ev {
                    SourceEvent::Shape(s) => sink(CellItem::Shape(&s)),
                    SourceEvent::Text(t) => {
                        let text = TextItem {
                            key: t.key,
                            string: resolve_text(self, t.string)?,
                            at: t.at,
                            rep: t.rep,
                            properties: t.properties,
                        };
                        sink(CellItem::Text(&text))
                    }
                    _ => Control::Continue,
                };
                stopped = c == Control::Stop;
                Ok(())
            });
            read?;
            if stopped {
                return Ok(());
            }
        }
        let mut failure: Option<IndexError> = None;
        self.instances(id, &mut |i| {
            let child = match self.cell(i.child) {
                Ok(c) => c.name.to_string(),
                Err(e) => {
                    failure = Some(e);
                    return Control::Stop;
                }
            };
            let item = InstanceRef {
                child,
                placement: i.placement,
                rep: i.rep,
                properties: i.properties,
            };
            sink(CellItem::Instance(&item))
        })?;
        failure.map_or(Ok(()), Err)
    }

    /// The whole of `cell_content_stream`, collected. For tests and small cells.
    pub fn cell_content(&self, id: CellId) -> Result<crate::model::CellContent, IndexError> {
        let mut content = crate::model::CellContent {
            name: self.cell(id)?.name.to_string(),
            shapes: Vec::new(),
            texts: Vec::new(),
            instances: Vec::new(),
        };
        self.cell_content_stream(id, &mut |item| {
            match item {
                CellItem::Shape(s) => content.shapes.push(s.clone()),
                CellItem::Text(t) => content.texts.push(t.clone()),
                CellItem::Instance(i) => content.instances.push(i.clone()),
            }
            Control::Continue
        })?;
        Ok(content)
    }
}
