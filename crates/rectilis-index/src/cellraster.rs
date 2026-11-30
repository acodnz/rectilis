// SPDX-License-Identifier: MIT OR Apache-2.0
//! Cell rasters: what a cell looks like from afar, as a small grid of how much of each cell each
//! layer covers, built from the cell's own level-of-detail query and kept for the rest of the
//! query so every placement of the cell reuses it.
//!
//! A raster is a pyramid: `side` cells a side (at most `RASTER_SIDE`), then half that, down to one
//! cell, each level the pooled coverage of the one below. A placement that shows the cell at a few
//! pixels picks the level whose cells are about a pixel, so what it costs to draw follows the
//! pixels it covers, not the shapes it holds. Coverage is measured by area (exact for the shapes
//! and summaries the level-of-detail query hands over, and spread evenly over a box for a summary),
//! so a raster is a pure function of the index and the options (a cell's own query starts at depth
//! 0, reads the cells below it and never rasters them in turn): the query's cache can drop one and
//! build it again with the same result.
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use rectilis_geom::Rect;

use crate::model::{CellId, LayerKey};
use crate::query::{CoverageGrid, GridLayer, Orient};

/// The most cells along a side of a raster's finest level.
pub const RASTER_SIDE: usize = 32;

/// The fewest cells to a side a raster is built at: a placement shown at a few pixels is built
/// at this, or at the next power of two above its pixels divided by `lod_instance_px`.
pub const RASTER_MIN_SIDE: usize = 4;

/// The most levels of a pyramid: `RASTER_SIDE`, half of it, ... 1 cells a side.
pub const LEVELS: usize = RASTER_SIDE.trailing_zeros() as usize + 1;

/// A raster keeps at most this many layers (8 KiB each while it is built); a cell with more is
/// not rastered and is read as before.
pub const RASTER_MAX_LAYERS: usize = 256;

/// The value of a fully covered cell.
pub const FULL: u8 = 255;

#[derive(Debug)]
/// A cell's coverage as a pyramid of grids, so a view too far out to read shapes can be
/// shaded from the cell alone.
pub struct CellRaster {
    /// The cell's box, which the grids span.
    pub bbox: Rect,
    /// Cells along a side of level 0.
    pub side: usize,
    /// Level `l` has `side >> l` cells a side; empty layers are left out.
    pub levels: Vec<Arc<[GridLayer]>>,
    /// About how much memory the raster holds.
    pub bytes: u64,
    /// How many levels below the cell its own query reached: what a descent would have needed
    /// of the depth limit, which is checked against it on every use.
    pub depth: u32,
}

impl CellRaster {
    /// The level whose cells are no bigger than `target` output units when the cell's box is
    /// `extent` output units on its longest side and level 0 has `side` cells a side; the
    /// coarsest such level, so the fewest cells.
    pub fn level_for(side: usize, extent: f64, target: f64) -> usize {
        let side = side.clamp(1, RASTER_SIDE);
        let cell = extent / side as f64;
        (0..side.trailing_zeros() as usize + 1)
            .rev()
            .find(|&l| cell * (1u32 << l) as f64 <= target)
            .unwrap_or(0)
    }

    /// One placement: the grids of `level` in the output box `bbox` with `orient`, for the layers
    /// `keep` allows (every neutral layer is kept); `None` when none is left. The layers are
    /// shared with other placements when all are kept.
    pub fn placement(
        &self,
        level: usize,
        bbox: Rect,
        orient: Orient,
        keep: &dyn Fn(LayerKey) -> bool,
    ) -> Option<CoverageGrid> {
        let layers = self.levels.get(level)?;
        if layers.is_empty() {
            return None;
        }
        let wanted = |g: &GridLayer| g.key.is_none_or(keep);
        let layers = if layers.iter().all(wanted) {
            Arc::clone(layers)
        } else {
            let kept: Arc<[GridLayer]> = layers.iter().filter(|g| wanted(g)).cloned().collect();
            if kept.is_empty() {
                return None;
            }
            kept
        };
        Some(CoverageGrid {
            bbox,
            side: (self.side >> level) as u32,
            orient,
            layers,
        })
    }
}

/// Builds a raster from area handed over in the cell's own coordinates.
pub struct RasterBuilder {
    bbox: Rect,
    /// Cells along a side of level 0: a power of two from 1 to `RASTER_SIDE`.
    side: usize,
    width: f64,
    height: f64,
    layers: BTreeMap<Option<LayerKey>, (Vec<f64>, u64)>,
    overflowed: bool,
    /// The columns and rows of the area being added, kept between calls so adding does not
    /// allocate.
    xs: Vec<(usize, f64)>,
    ys: Vec<(usize, f64)>,
}

impl RasterBuilder {
    /// A builder for `bbox` at `side` cells to a side, which is rounded to a power of two between
    /// 1 and `RASTER_SIDE`.
    pub fn new(bbox: Rect, side: usize) -> RasterBuilder {
        let side = side
            .clamp(1, RASTER_SIDE)
            .next_power_of_two()
            .min(RASTER_SIDE);
        RasterBuilder {
            bbox,
            side,
            width: bbox.width() as f64,
            height: bbox.height() as f64,
            layers: BTreeMap::new(),
            overflowed: false,
            xs: Vec::new(),
            ys: Vec::new(),
        }
    }

    /// The columns (or rows) of `[lo, hi]` inside the box along an axis that starts at `origin`
    /// and is `extent` long, with the share of `[lo, hi]` each holds.
    fn shares(
        side: usize,
        origin: i64,
        extent: f64,
        lo: i64,
        hi: i64,
        out: &mut Vec<(usize, f64)>,
    ) {
        out.clear();
        let n = side as f64;
        let (a, b) = (
            (i128::from(lo) - i128::from(origin)) as f64,
            (i128::from(hi) - i128::from(origin)) as f64,
        );
        if extent.partial_cmp(&0.0) != Some(std::cmp::Ordering::Greater) {
            out.push((0, 1.0));
            return;
        }
        if b <= a {
            let i = (a / extent * n).floor();
            if i >= 0.0 && i < n {
                out.push((i as usize, 1.0));
            }
            return;
        }
        let step = extent / n;
        let first = (a.max(0.0) / step).floor() as usize;
        let last = ((b.min(extent) / step).ceil() as usize).min(side);
        for i in first..last {
            let (l, h) = (a.max(i as f64 * step), b.min((i + 1) as f64 * step));
            if h > l {
                out.push((i, (h - l) / (b - a)));
            }
        }
    }

    /// Adds `area` (in the cell's square units) of `key` spread over the cells `r` meets in
    /// proportion to how much of `r` each holds; the part of `r` outside the box is dropped.
    /// `count` is added to the layer's count.
    pub fn add_area(&mut self, key: Option<LayerKey>, r: &Rect, area: f64, count: u64) {
        if self.layers.len() >= RASTER_MAX_LAYERS && !self.layers.contains_key(&key) {
            self.overflowed = true;
            return;
        }
        let side = self.side;
        let entry = self
            .layers
            .entry(key)
            .or_insert_with(|| (vec![0.0; side * side], 0));
        entry.1 = entry.1.saturating_add(count);
        if !(area > 0.0 && area.is_finite()) {
            return;
        }
        Self::shares(
            side,
            self.bbox.min.x,
            self.width,
            r.min.x,
            r.max.x,
            &mut self.xs,
        );
        Self::shares(
            side,
            self.bbox.min.y,
            self.height,
            r.min.y,
            r.max.y,
            &mut self.ys,
        );
        for &(iy, sy) in &self.ys {
            for &(ix, sx) in &self.xs {
                entry.0[iy * side + ix] += area * sx * sy;
            }
        }
    }

    /// Adds a grid handed over by a query of the cell, in the cell's own coordinates.
    pub fn add_grid(&mut self, g: &CoverageGrid) {
        let n = g.side as usize;
        for (k, layer) in g.layers.iter().enumerate() {
            let top = f64::from(layer.top.max(1));
            let mut first = true;
            for oy in 0..n {
                for ox in 0..n {
                    let v = g.value(k, ox, oy);
                    if v == 0 {
                        continue;
                    }
                    let r = g.cell_rect(ox, oy);
                    let area = f64::from(v) / top * r.area() as f64;
                    self.add_area(layer.key, &r, area, if first { layer.count } else { 0 });
                    first = false;
                }
            }
        }
    }

    /// Whether the cell had more layers than a raster keeps; then it has no raster.
    pub fn overflowed(&self) -> bool {
        self.overflowed
    }

    /// The raster built so far, as one value per grid cell.
    pub fn finish(self, depth: u32) -> CellRaster {
        let cell = (self.width / self.side as f64) * (self.height / self.side as f64);
        let mut levels: Vec<Vec<GridLayer>> = (0..self.side.trailing_zeros() as usize + 1)
            .map(|_| Vec::new())
            .collect();
        let mut bytes = 0u64;
        for (key, (area, count)) in self.layers {
            if area.iter().all(|&a| a <= 0.0) {
                continue;
            }
            let mut side = self.side;
            let mut sums = area;
            for (l, level) in levels.iter_mut().enumerate() {
                let pooled = (1usize << l) as f64;
                let scale = if cell > 0.0 {
                    f64::from(FULL) / (cell * pooled * pooled)
                } else {
                    0.0
                };
                let cells: Box<[u8]> = sums
                    .iter()
                    .map(|&a| {
                        if a <= 0.0 {
                            0
                        } else {
                            ((a * scale).min(f64::from(FULL)).round() as u8).max(1)
                        }
                    })
                    .collect();
                bytes += cells.len() as u64 + 64;
                level.push(GridLayer {
                    key,
                    cells,
                    top: FULL,
                    count,
                });
                if side == 1 {
                    break;
                }
                side /= 2;
                sums = (0..side * side)
                    .map(|i| {
                        let (x, y) = (i % side * 2, i / side * 2);
                        let w = side * 2;
                        sums[y * w + x]
                            + sums[y * w + x + 1]
                            + sums[(y + 1) * w + x]
                            + sums[(y + 1) * w + x + 1]
                    })
                    .collect();
            }
        }
        CellRaster {
            bbox: self.bbox,
            side: self.side,
            levels: levels.into_iter().map(Arc::from).collect(),
            bytes: bytes + 128,
            depth,
        }
    }
}

/// Rasters kept for one query. When they would outgrow `budget` all are dropped, which changes
/// only how often one is built again.
pub struct RasterCache {
    map: HashMap<(u32, u8), Arc<CellRaster>>,
    bytes: u64,
    budget: u64,
}

impl RasterCache {
    /// An empty cache that holds at most `budget` bytes of rasters.
    pub fn new(budget: u64) -> RasterCache {
        RasterCache {
            map: HashMap::new(),
            bytes: 0,
            budget,
        }
    }

    /// The raster of `id` built at `res` cells to a side.
    pub fn get(&self, id: CellId, res: usize) -> Option<Arc<CellRaster>> {
        self.map.get(&(id.0, res.min(RASTER_SIDE) as u8)).cloned()
    }

    /// Keeps a raster for a cell at one resolution. When the cache would outgrow its budget
    /// every raster is dropped first, which costs only a rebuild.
    pub fn insert(&mut self, id: CellId, res: usize, raster: Arc<CellRaster>) {
        if self.bytes.saturating_add(raster.bytes) > self.budget {
            self.map.clear();
            self.bytes = 0;
        }
        self.bytes += raster.bytes;
        self.map.insert((id.0, res.min(RASTER_SIDE) as u8), raster);
    }
}
