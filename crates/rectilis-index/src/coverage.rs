// SPDX-License-Identifier: MIT OR Apache-2.0
//! Coverage grids: how much of each cell of a coarse grid over a tile's loose bounds a layer's
//! shapes cover, as a byte per cell.
//!
//! Shapes are measured by their bounding boxes, as the tile summaries measure them, so a
//! Manhattan rectangle is exact and a polygon is an upper bound. A grid lets a view that shows
//! the tile at a few pixels draw it without reading the tile. The grids of a tile part are stored
//! in the order of the part's summaries and DEFLATE-compressed together.
use std::sync::atomic::{AtomicUsize, Ordering};

use rectilis_geom::{Point, Rect};

use crate::blocks::{MAX_BLOCK_RAW, compress, inflate};
use crate::error::IndexError;
use crate::format::{COVERAGE_GRID, FINE_GRID};
use crate::model::{Rep, rep_bbox};

/// Bytes in one grid.
pub const CELLS: usize = COVERAGE_GRID * COVERAGE_GRID;

/// Repetitions of up to this many copies are measured copy by copy; more are spread evenly over
/// their box.
const EXACT_COPIES: u64 = 16;

/// The box a tile's grid spans, given its loose bounds: those are inclusive of their last unit,
/// so the grid reaches one past, which makes the cells a power-of-two fraction of the tile's side
/// and so line up with the tiles below it.
pub fn grid_bounds(loose: &Rect) -> Rect {
    Rect {
        min: loose.min,
        max: Point::new(loose.max.x.saturating_add(1), loose.max.y.saturating_add(1)),
    }
}

/// The edges of the grid's `COVERAGE_GRID` columns (or rows) along one axis: `COVERAGE_GRID + 1`
/// values from `lo` to `hi`. The same edges serve the builder and the query, so the cells tile
/// the bounds exactly.
pub fn edges(lo: i64, hi: i64) -> [i64; COVERAGE_GRID + 1] {
    let span = i128::from(hi) - i128::from(lo);
    std::array::from_fn(|i| (i128::from(lo) + span * i as i128 / COVERAGE_GRID as i128) as i64)
}

/// The box of cell `(ix, iy)` of a grid over `bounds`.
pub fn cell_rect(bounds: &Rect, ix: usize, iy: usize) -> Rect {
    let (xs, ys) = (
        edges(bounds.min.x, bounds.max.x),
        edges(bounds.min.y, bounds.max.y),
    );
    Rect {
        min: Point::new(xs[ix], ys[iy]),
        max: Point::new(xs[ix + 1], ys[iy + 1]),
    }
}

/// The edges of a grid's columns (or rows) along one axis, `edges` computed one at a time.
struct Axis {
    lo: i64,
    span: i128,
    /// log2 of the number of cells.
    shift: u32,
}

impl Axis {
    fn new(lo: i64, hi: i64, cells: usize) -> Axis {
        Axis {
            lo,
            span: i128::from(hi) - i128::from(lo),
            shift: cells.trailing_zeros(),
        }
    }

    /// Edge `i`, the same value as `edges(lo, hi)[i]` for a grid of `cells` cells.
    fn edge(&self, i: usize) -> i64 {
        if self.span < 1 << 56 {
            // `i` is at most 2^8, so the product stays in a u64.
            (i128::from(self.lo) + i128::from((self.span as u64 * i as u64) >> self.shift)) as i64
        } else {
            (i128::from(self.lo) + ((self.span * i as i128) >> self.shift)) as i64
        }
    }

    /// The first and last cell that `[lo, hi]` overlaps with a positive length; `None` when it
    /// overlaps none.
    fn cells(&self, lo: i64, hi: i64) -> Option<(usize, usize)> {
        let n = 1usize << self.shift;
        if hi <= lo || self.span <= 0 {
            return None;
        }
        let guess = |v: i64| -> usize {
            let at = (i128::from(v) - i128::from(self.lo)) as f64 * n as f64 / self.span as f64;
            (at.max(0.0) as usize).min(n - 1)
        };
        // The first cell whose far edge is past `lo`.
        let mut first = guess(lo);
        while first > 0 && self.edge(first) > lo {
            first -= 1;
        }
        while first + 1 < n && self.edge(first + 1) <= lo {
            first += 1;
        }
        // The last cell whose near edge is before `hi`.
        let mut last = guess(hi);
        while last + 1 < n && self.edge(last + 1) < hi {
            last += 1;
        }
        while last > 0 && self.edge(last) >= hi {
            last -= 1;
        }
        (first <= last && self.edge(first + 1) > lo && self.edge(last) < hi)
            .then_some((first, last))
    }

    /// The length of `[lo, hi]` inside cell `i`.
    fn overlap(&self, i: usize, lo: i64, hi: i64) -> f64 {
        let (l, h) = (lo.max(self.edge(i)), hi.min(self.edge(i + 1)));
        if h > l {
            (i128::from(h) - i128::from(l)) as f64
        } else {
            0.0
        }
    }
}

static LIVE_GRIDS: AtomicUsize = AtomicUsize::new(0);
static PEAK_GRIDS: AtomicUsize = AtomicUsize::new(0);

/// The most accumulators alive at once since [`reset_peak_accumulators`], over every thread: the
/// number of coverage grids being built at a time, for tests of how much a build holds.
#[doc(hidden)]
pub fn peak_accumulators() -> usize {
    PEAK_GRIDS.load(Ordering::Relaxed)
}

/// Starts [`peak_accumulators`] again from the accumulators alive now.
#[doc(hidden)]
pub fn reset_peak_accumulators() {
    PEAK_GRIDS.store(LIVE_GRIDS.load(Ordering::Relaxed), Ordering::Relaxed);
}

impl Drop for Accumulator {
    fn drop(&mut self) {
        LIVE_GRIDS.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Sums the area of boxes over the cells of a square grid.
pub struct Accumulator {
    bounds: Rect,
    /// Cells along a side; a power of two.
    side: usize,
    area: Vec<f64>,
    columns: Vec<f64>,
    rows: Vec<f64>,
}

impl Accumulator {
    /// A grid of `COVERAGE_GRID` cells a side.
    pub fn new(bounds: Rect) -> Accumulator {
        Accumulator::with_side(bounds, COVERAGE_GRID)
    }

    /// A grid of `side` cells a side; `side` must be a power of two.
    pub fn with_side(bounds: Rect, side: usize) -> Accumulator {
        assert!(side.is_power_of_two() && side <= 1 << 8);
        let live = LIVE_GRIDS.fetch_add(1, Ordering::Relaxed) + 1;
        PEAK_GRIDS.fetch_max(live, Ordering::Relaxed);
        Accumulator {
            bounds,
            side,
            area: vec![0.0; side * side],
            columns: Vec::new(),
            rows: Vec::new(),
        }
    }

    /// Adds `weight` times the area of `r` inside each cell. `false` (nothing added) when `r`
    /// leaves the bounds.
    pub fn add(&mut self, r: &Rect, weight: f64) -> bool {
        let b = self.bounds;
        if r.min.x < b.min.x || r.min.y < b.min.y || r.max.x > b.max.x || r.max.y > b.max.y {
            return false;
        }
        let (ax, ay) = (
            Axis::new(b.min.x, b.max.x, self.side),
            Axis::new(b.min.y, b.max.y, self.side),
        );
        let (Some((x0, x1)), Some((y0, y1))) =
            (ax.cells(r.min.x, r.max.x), ay.cells(r.min.y, r.max.y))
        else {
            return true;
        };
        self.columns.clear();
        self.columns
            .extend((x0..=x1).map(|i| ax.overlap(i, r.min.x, r.max.x)));
        self.rows.clear();
        self.rows
            .extend((y0..=y1).map(|i| ay.overlap(i, r.min.y, r.max.y)));
        for (dy, &h) in self.rows.iter().enumerate() {
            let row = &mut self.area[(y0 + dy) * self.side + x0..][..self.columns.len()];
            for (cell, &w) in row.iter_mut().zip(&self.columns) {
                *cell += weight * w * h;
            }
        }
        true
    }

    /// Adds `total` area spread over the cells in proportion to how much of `r` each holds.
    /// `false` when `r` leaves the bounds.
    pub fn spread(&mut self, r: &Rect, total: f64) -> bool {
        let area = r.area() as f64;
        if area <= 0.0 {
            let b = &self.bounds;
            return !(r.min.x < b.min.x
                || r.min.y < b.min.y
                || r.max.x > b.max.x
                || r.max.y > b.max.y);
        }
        self.add(r, total / area)
    }

    /// Adds every copy of a shape with box `base` under `rep`. `false` when a copy leaves the
    /// bounds.
    pub fn add_shape(&mut self, base: &Rect, rep: Option<&Rep>) -> bool {
        let Some(rep) = rep else {
            return self.add(base, 1.0);
        };
        let copies = rep.count();
        if copies > EXACT_COPIES {
            let Some(whole) = rep_bbox(base, Some(rep)) else {
                return false;
            };
            return self.spread(&whole, base.area() as f64 * copies as f64);
        }
        let mut ok = true;
        let mut put = |ox: i128, oy: i128, this: &mut Accumulator| {
            let shift = |p: Point| -> Option<Point> {
                Some(Point::new(
                    i64::try_from(i128::from(p.x) + ox).ok()?,
                    i64::try_from(i128::from(p.y) + oy).ok()?,
                ))
            };
            match (shift(base.min), shift(base.max)) {
                (Some(min), Some(max)) => ok &= this.add(&Rect { min, max }, 1.0),
                _ => ok = false,
            }
        };
        match rep {
            Rep::Grid {
                cols,
                rows,
                col_step,
                row_step,
            } => {
                for i in 0..*cols {
                    for j in 0..*rows {
                        put(
                            i128::from(i) * i128::from(col_step.x)
                                + i128::from(j) * i128::from(row_step.x),
                            i128::from(i) * i128::from(col_step.y)
                                + i128::from(j) * i128::from(row_step.y),
                            self,
                        );
                    }
                }
            }
            Rep::Explicit(offsets) => {
                for o in offsets {
                    put(i128::from(o.x), i128::from(o.y), self);
                }
            }
        }
        ok
    }

    /// Each cell's covered share scaled to `0..=top`, rounded; a cell with any coverage is never
    /// 0. A cell is the box the integer edges give it (see [`Axis::edge`]), so its share is of
    /// its own area.
    fn quantise_to(&self, top: f64) -> Vec<u8> {
        let b = &self.bounds;
        let (ax, ay) = (
            Axis::new(b.min.x, b.max.x, self.side),
            Axis::new(b.min.y, b.max.y, self.side),
        );
        let widths: Vec<f64> = (0..self.side)
            .map(|i| (i128::from(ax.edge(i + 1)) - i128::from(ax.edge(i))) as f64)
            .collect();
        let heights: Vec<f64> = (0..self.side)
            .map(|i| (i128::from(ay.edge(i + 1)) - i128::from(ay.edge(i))) as f64)
            .collect();
        self.area
            .iter()
            .enumerate()
            .map(|(i, &covered)| {
                if covered <= 0.0 {
                    return 0;
                }
                let cell_area = widths[i % self.side] * heights[i / self.side];
                let share = if cell_area > 0.0 {
                    covered / cell_area
                } else {
                    1.0
                };
                ((share.min(1.0) * top).round() as u8).max(1)
            })
            .collect()
    }

    /// Each cell's covered share as a byte; a cell with any coverage is never 0.
    pub fn quantise(&self) -> [u8; CELLS] {
        let mut out = [0u8; CELLS];
        out.copy_from_slice(&self.quantise_to(255.0));
        out
    }

    /// Each cell's covered share in sixteenths less one, `0..=FINE_TOP`, one cell to a byte.
    pub fn quantise_fine(&self) -> Vec<u8> {
        self.quantise_to(f64::from(FINE_TOP))
    }
}

/// Compresses `grids`, concatenated; returns the bytes and their CRC32.
pub fn encode(grids: &[[u8; CELLS]]) -> (Vec<u8>, u32) {
    let raw: Vec<u8> = grids.iter().flatten().copied().collect();
    compress(&raw)
}

/// Verifies and inflates `layers` grids. `layers` is checked against `MAX_BLOCK_RAW` before
/// anything is allocated.
pub fn decode(data: &[u8], layers: u32, crc32: u32) -> Result<Vec<u8>, IndexError> {
    let raw_len = u64::from(layers) * CELLS as u64;
    if raw_len > MAX_BLOCK_RAW {
        return Err(IndexError::Corrupt {
            what: "coverage grids over the block limit",
            offset: 0,
        });
    }
    inflate(data, raw_len as u32, crc32)
}

// ---------------------------------------------------------------------------------------
// Fine grids.
// ---------------------------------------------------------------------------------------

/// Cells in one fine grid.
pub const FINE_CELLS: usize = FINE_GRID * FINE_GRID;

/// The most a stored fine cell holds: four bits.
pub const FINE_TOP: u8 = 15;

/// A tile part with fewer shapes than this has no fine grids: its shapes are cheaper to read than
/// its grids would be to keep. A part that has them has one for every layer it holds, so a view
/// that draws it from them reads none of its shapes.
pub const FINE_PART_MIN: u64 = 1_024;

/// A part with more layers than this has no fine grids, and one with more than
/// `COVERAGE_MAX_LAYERS` has no coverage grids either: each layer of a part costs 8 KiB (coarse)
/// or 32 KiB (fine) while the grids are built and 1 KiB or 4 KiB when they are read, and a part
/// can hold a layer for every shape. A reader gives a part over the limits no grids, so what an
/// index holds cannot make a query allocate more.
pub const FINE_MAX_LAYERS: usize = 256;
/// See [`FINE_MAX_LAYERS`].
pub const COVERAGE_MAX_LAYERS: usize = 1_024;

/// Bytes of the box a fine blob starts with.
const FINE_HEAD: usize = 32;

/// Bytes a stored grid takes: the cells, two to a byte, low nibble first, in rows from `min.y`.
const FINE_STORED: usize = FINE_CELLS / 2;

/// The fine grids of a tile part: the box they span and, per summary of the part, a grid of
/// `FINE_CELLS` values in `0..=FINE_TOP`, the share of the cell covered in fifteenths.
#[derive(Debug)]
pub struct FineGrids {
    /// The box the grids span, which is the part's own shapes rather than its tile.
    pub bounds: Rect,
    /// One grid per summary of the part, in the order of those summaries.
    pub layers: Vec<Vec<u8>>,
}

/// The inflated bytes of the grids of a fine blob for `layers` summaries.
pub fn fine_raw_len(layers: u32) -> u64 {
    u64::from(layers) * FINE_STORED as u64
}

/// A fine blob is the box the grids span, as `FINE_HEAD` bytes of `min.x`, `min.y`, `max.x`,
/// `max.y` (`i64`, little-endian), then the DEFLATE of the grids; the CRC32 covers all of it. The
/// box is outside the compressed part so that a query can tell whether the grids are worth
/// inflating without inflating them.
///
/// Compresses the fine grids of a part; returns the blob and its CRC32. A grid holds `FINE_CELLS`
/// values of at most `FINE_TOP`; a grid of another length is stored as zeros.
pub fn encode_fine(bounds: &Rect, grids: &[Vec<u8>]) -> (Vec<u8>, u32) {
    let mut raw = Vec::with_capacity(fine_raw_len(grids.len() as u32) as usize);
    for cells in grids {
        if cells.len() == FINE_CELLS {
            raw.extend(cells.chunks(2).map(|p| p[0] | p[1] << 4));
        } else {
            raw.resize(raw.len() + FINE_STORED, 0);
        }
    }
    let (packed, _) = compress(&raw);
    let mut blob = Vec::with_capacity(FINE_HEAD + packed.len());
    for v in [bounds.min.x, bounds.min.y, bounds.max.x, bounds.max.y] {
        blob.extend_from_slice(&v.to_le_bytes());
    }
    blob.extend_from_slice(&packed);
    let crc = crc32fast::hash(&blob);
    (blob, crc)
}

/// The box of a fine blob, read without inflating or checking anything: for deciding whether to
/// go on. `None` when the blob is too short or the box is empty.
pub fn peek_fine_box(data: &[u8]) -> Option<Rect> {
    let head = data.get(..FINE_HEAD)?;
    let word = |i: usize| i64::from_le_bytes(head[i * 8..i * 8 + 8].try_into().expect("8 bytes"));
    let bounds = Rect {
        min: Point::new(word(0), word(1)),
        max: Point::new(word(2), word(3)),
    };
    (bounds.min.x < bounds.max.x && bounds.min.y < bounds.max.y).then_some(bounds)
}

/// Verifies and inflates the fine grids of a part with `layers` summaries. `layers` is checked
/// against `MAX_BLOCK_RAW` before anything is allocated; a box that is not strictly positive on
/// both axes is `Corrupt`.
pub fn decode_fine(data: &[u8], layers: u32, crc32: u32) -> Result<FineGrids, IndexError> {
    let raw_len = fine_raw_len(layers);
    if raw_len > MAX_BLOCK_RAW {
        return Err(IndexError::Corrupt {
            what: "fine coverage grids over the block limit",
            offset: 0,
        });
    }
    if crc32fast::hash(data) != crc32 {
        return Err(IndexError::Corrupt {
            what: "block checksum mismatch",
            offset: 0,
        });
    }
    let Some(bounds) = peek_fine_box(data) else {
        return Err(IndexError::Corrupt {
            what: "fine coverage box is empty",
            offset: 0,
        });
    };
    let packed = &data[FINE_HEAD..];
    let raw = inflate(packed, raw_len as u32, crc32fast::hash(packed))?;
    let (stored, _) = raw.as_chunks::<FINE_STORED>();
    let layers = stored
        .iter()
        .map(|g| g.iter().flat_map(|&b| [b & 15, b >> 4]).collect())
        .collect();
    Ok(FineGrids { bounds, layers })
}

/// The box of cell `(ix, iy)` of a fine grid over `bounds`.
pub fn fine_cell_rect(bounds: &Rect, ix: usize, iy: usize) -> Rect {
    let (ax, ay) = (
        Axis::new(bounds.min.x, bounds.max.x, FINE_GRID),
        Axis::new(bounds.min.y, bounds.max.y, FINE_GRID),
    );
    Rect {
        min: Point::new(ax.edge(ix), ay.edge(iy)),
        max: Point::new(ax.edge(ix + 1), ay.edge(iy + 1)),
    }
}
