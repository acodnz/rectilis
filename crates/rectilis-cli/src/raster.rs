// SPDX-License-Identifier: MIT OR Apache-2.0
//! Query results drawn for `render`: database units map to pixels with y up. A polygon is painted
//! in the order it arrives at 60 % alpha in its layer's colour: with tiny-skia, an axis-parallel
//! rectangle of a few hundred pixels or less blended straight into the picture by each pixel's
//! exact share (the rasteriser's setup would cost more than the pixels), and a polygon of at most
//! `ACCUMULATE_PX` pixels on a side, too small to have an edge worth drawing, added by its exact
//! area to the coverage buffer as a summary is. A `Density`, a `CellBox` and a `CoverageGrid` are
//! summaries of many shapes, so they are not painted one by one: each adds the share of every
//! pixel it covers, times how much of its own box (or cell) is covered, to a per-pixel coverage
//! buffer for its layer's colour (or the neutral grey of a `CellBox`), and `finish` composites the
//! buffers over the picture in one pass at 60 % alpha times the pixel's total coverage, capped at
//! one, the highest layer last. The buffers are allocated in tiles as they are touched. The
//! picture depends only on the image and the query: if the buffers would outgrow the memory they
//! were given, drawing stops and `over_budget` says so, rather than compositing early (which
//! would blend overlapping summaries twice).
use std::panic::{self, AssertUnwindSafe};

use rectilis_geom::{Point, Rect, clip_polygon_to_rect};
use rectilis_index::model::LayerKey;
use rectilis_index::query::{CellBox, CoverageGrid, Cut, Density, ShapeBatch};
use rectilis_index::style::{
    DEPTH_CUT, FILL_ALPHA as ALPHA, LayerStyles, LineStyle, NEUTRAL, Stipple, cell_box_colour,
    cell_box_coverage, cell_box_outlined, dash_pixels, dash_runs, density_coverage, frame_end,
    frame_pixels, frame_reach, outline_edges, outline_shown, slanted_band,
};
use tiny_skia::{
    Color, FillRule, FilterQuality, Paint, PathBuilder, Pattern, Pixmap, PremultipliedColorU8,
    SpreadMode, Stroke, Transform,
};

/// A polygon whose box is no more than this many pixels on its longest side is added to the
/// coverage buffer by area instead of being filled by the rasteriser (about 3 microseconds each).
pub const ACCUMULATE_PX: f64 = 2.0;

/// A rectangle (however many vertices it is written with) of up to this many pixels is painted
/// straight into the picture, each pixel blended by its exact share, in the order it arrives like
/// any other polygon: the rasteriser's path setup costs about as much as this many pixels.
pub const DIRECT_RECT_PX: f64 = 600.0;

/// Pixels along the side of one tile of a coverage buffer.
const TILE: u32 = 32;
const TILE_CELLS: usize = (TILE * TILE) as usize;

/// Buffers whose pixels share a tile: the coverage of `LANES` colours at one pixel is `LANES`
/// floats side by side, so a summary that touches many layers of the same pixels stays in a few
/// cache lines.
const LANES: usize = 4;
const TILE_FLOATS: usize = TILE_CELLS * LANES;

/// Marks a tile that has not been made.
const ABSENT: u32 = u32::MAX;

/// What one coverage buffer is laid over the picture in: a layer's fill colour and stipple (layers
/// that share both share a buffer), the neutral grey of a `CellBox`, or a depth cut's colour.
#[derive(Clone, Debug, PartialEq, Eq)]
struct SlotPaint {
    colour: [u8; 3],
    /// `None` for a solid fill.
    stipple: Option<Stipple>,
}

/// The buffers a canvas drawing `styles` keeps: one for each different fill (colour and stipple)
/// of a layer, then the neutral one and the depth cut's. A depth cut needs a buffer of its own
/// and not a second colour over the neutral one: two reasons sharing a buffer add their coverage,
/// and the neutral colour at a higher coverage is the colour a denser summary already has (ADR
/// 0003). Also which buffer each layer, by position, fills.
fn slots_of(styles: &LayerStyles) -> (Vec<SlotPaint>, Vec<usize>) {
    let mut paints: Vec<SlotPaint> = Vec::new();
    let layer_slot = styles
        .iter()
        .map(|s| {
            let paint = SlotPaint {
                colour: s.colour,
                stipple: (!s.stipple.is_solid()).then(|| s.stipple.clone()),
            };
            paints.iter().position(|p| *p == paint).unwrap_or_else(|| {
                paints.push(paint);
                paints.len() - 1
            })
        })
        .collect();
    for colour in [NEUTRAL, DEPTH_CUT] {
        paints.push(SlotPaint {
            colour,
            stipple: None,
        });
    }
    (paints, layer_slot)
}

/// How many coverage buffers a canvas drawing `styles` keeps; see [`worst_case_bytes`].
pub fn slot_count(styles: &LayerStyles) -> usize {
    slots_of(styles).0.len()
}

/// The coverage buffers: one per colour, allocated by tiles of `TILE` pixels square as touched,
/// `LANES` colours to a tile.
struct Accumulator {
    /// Tiles across the image, for the index of each group's tiles.
    columns: u32,
    rows: u32,
    /// For each group, where each of its tiles is in `tiles` (`ABSENT` before it is made); a
    /// group's table is allocated when its first tile is.
    index: Vec<Vec<u32>>,
    tiles: Vec<Box<[f32; TILE_FLOATS]>>,
    /// Bytes the tiles may hold.
    limit: usize,
    /// Set when a tile was needed past `limit`; nothing more is added.
    over: bool,
}

/// What one tile of a group costs in memory, and what the table that finds it adds.
pub const COVERAGE_TILE_BYTES: u64 = std::mem::size_of::<[f32; TILE_FLOATS]>() as u64;
pub const TILE_MAP_OVERHEAD: u64 = 64;
const TILE_BYTES: usize = COVERAGE_TILE_BYTES as usize;

/// The most memory the coverage buffers of a `width` x `height` image of `slots` buffers
/// ([`slot_count`]) can come to: every group of every tile.
pub fn worst_case_bytes(width: u32, height: u32, slots: usize) -> u64 {
    let tiles = u64::from(width.div_ceil(TILE)) * u64::from(height.div_ceil(TILE));
    tiles * slots.div_ceil(LANES) as u64 * (COVERAGE_TILE_BYTES + TILE_MAP_OVERHEAD)
}

impl Accumulator {
    /// The tile of `group` at `(tx, ty)`, made if it is not there; `None`, with `over` set, when
    /// it would not fit.
    fn tile(&mut self, group: usize, tx: u32, ty: u32) -> Option<&mut [f32; TILE_FLOATS]> {
        let at = self.tile_at(group, tx, ty)?;
        Some(&mut self.tiles[at])
    }

    /// Where the tile of `group` at `(tx, ty)` is in `tiles`, made if it is not there.
    fn tile_at(&mut self, group: usize, tx: u32, ty: u32) -> Option<usize> {
        let table = &mut self.index[group];
        if table.is_empty() {
            table.resize((self.columns * self.rows) as usize, ABSENT);
        }
        let cell = (ty * self.columns + tx) as usize;
        let mut at = table[cell];
        if at == ABSENT {
            if self.tiles.len() * TILE_BYTES >= self.limit {
                self.over = true;
                return None;
            }
            at = self.tiles.len() as u32;
            table[cell] = at;
            self.tiles.push(Box::new([0.0; TILE_FLOATS]));
        }
        Some(at as usize)
    }
}

/// Lays the coverage of one row of tiles, `ty`, over its rows of pixels (`rows` starts at the
/// first of them, which is row `first_row` of the whole picture, where stipples are laid from).
#[allow(clippy::too_many_arguments)]
fn composite_band(
    rows: &mut [u8],
    ty: u32,
    width: u32,
    columns: u32,
    index: &[Vec<u32>],
    tiles: &[Box<[f32; TILE_FLOATS]>],
    order: &[usize],
    paints: &[SlotPaint],
    first_row: u32,
) {
    let height = (rows.len() / (width as usize * 4)) as u32;
    let groups = index.len();
    let mut group_tiles: Vec<Option<&[f32; TILE_FLOATS]>> = vec![None; groups];
    let mut cover = vec![0f32; groups * LANES];
    for tx in 0..columns {
        let at = (ty * columns + tx) as usize;
        for (g, slot) in group_tiles.iter_mut().enumerate() {
            let i = index[g].get(at).copied().unwrap_or(ABSENT);
            *slot = (i != ABSENT).then(|| &*tiles[i as usize]);
        }
        if group_tiles.iter().all(Option::is_none) {
            continue;
        }
        for ly in 0..TILE.min(height) {
            for lx in 0..TILE {
                let px = tx * TILE + lx;
                if px >= width {
                    break;
                }
                let cell = (ly * TILE + lx) as usize * LANES;
                for (g, tile) in group_tiles.iter().enumerate() {
                    let lanes = &mut cover[g * LANES..(g + 1) * LANES];
                    match tile {
                        Some(tile) => lanes.copy_from_slice(&tile[cell..cell + LANES]),
                        None => lanes.fill(0.0),
                    }
                }
                let py = first_row + ty * TILE + ly;
                let at = ((ly * width + px) * 4) as usize;
                let mut colour = [
                    f32::from(rows[at]),
                    f32::from(rows[at + 1]),
                    f32::from(rows[at + 2]),
                ];
                let mut touched = false;
                for &slot in order {
                    let cover = cover[slot];
                    if cover <= 0.0 {
                        continue;
                    }
                    let paint = &paints[slot];
                    if paint.stipple.as_ref().is_some_and(|s| !s.covers(px, py)) {
                        continue;
                    }
                    touched = true;
                    let rgb = paint.colour;
                    let a = ALPHA * cover.min(1.0);
                    for (c, v) in colour.iter_mut().zip(rgb) {
                        *c += (f32::from(v) - *c) * a;
                    }
                }
                if touched {
                    for (c, v) in colour.iter().enumerate() {
                        rows[at + c] = v.round() as u8;
                    }
                }
            }
        }
    }
}

/// Adds layer `k` of `g` to the buffer of `slot`, its cells placed as `plan` says. `false` when
/// the buffers are out of memory.
fn draw_layer(acc: &mut Accumulator, plan: &Plan, g: &CoverageGrid, k: usize, slot: usize) -> bool {
    let n = g.side as usize;
    let top = f32::from(g.layers[k].top.max(1));
    let lane = slot % LANES;
    let group = slot / LANES;
    let mut here: Option<((u32, u32), usize)> = None;
    for oy in 0..n {
        let rows = plan.rows.of(oy);
        if rows.is_empty() {
            continue;
        }
        for ox in 0..n {
            let v = g.value(k, ox, oy);
            if v == 0 {
                continue;
            }
            let weight = f32::from(v) / top;
            for &(py, sy) in rows {
                for &(px, sx) in plan.cols.of(ox) {
                    let at = (px / TILE, py / TILE);
                    let index = match here {
                        Some((key, index)) if key == at => index,
                        _ => {
                            let Some(index) = acc.tile_at(group, at.0, at.1) else {
                                return false;
                            };
                            here = Some((at, index));
                            index
                        }
                    };
                    acc.tiles[index][((py % TILE) * TILE + px % TILE) as usize * LANES + lane] +=
                        sx * sy * weight;
                }
            }
        }
    }
    true
}

/// How the cells of a grid along one axis fall on pixels: for each cell the pixels it overlaps and
/// by how much of each (in pixels, up to one).
struct Strips {
    /// Where cell `i`'s pixels start in `pixels`; `n + 1` entries.
    start: Vec<usize>,
    pixels: Vec<(u32, f32)>,
}

impl Strips {
    /// From the `n + 1` edges of the cells in pixels (ascending or descending), for an axis of
    /// `limit` pixels.
    fn new(edges: &[f64], limit: f64) -> Strips {
        let mut start = vec![0];
        let mut pixels = Vec::new();
        for w in edges.windows(2) {
            let (lo, hi) = (w[0].min(w[1]), w[0].max(w[1]));
            if lo.is_finite() && hi.is_finite() && hi > 0.0 && lo < limit && hi > lo {
                let first = lo.max(0.0).floor() as u32;
                let last = (hi.min(limit).ceil() as u32).min(limit as u32);
                for p in first..last {
                    let share = (hi.min(f64::from(p) + 1.0) - lo.max(f64::from(p))).max(0.0);
                    if share > 0.0 {
                        pixels.push((p, share as f32));
                    }
                }
            }
            start.push(pixels.len());
        }
        Strips { start, pixels }
    }

    fn of(&self, i: usize) -> &[(u32, f32)] {
        &self.pixels[self.start[i]..self.start[i + 1]]
    }
}

/// The pixels the cells of a `side` x `side` grid over `bbox` fall on.
struct Plan {
    bbox: Rect,
    side: u32,
    cols: Strips,
    rows: Strips,
}

pub struct Canvas {
    pixmap: Pixmap,
    acc: Accumulator,
    /// Outlines several pixels across, each in its own colour, drawn after the summaries.
    outlines: Vec<(tiny_skia::Rect, [u8; 3])>,
    window: Rect,
    /// The rows of the whole image this canvas holds start at `first_row`, of `full_height`.
    full_height: u32,
    first_row: u32,
    /// The window grown by two pixels each way: polygons are cut to it so the rasteriser never
    /// sees coordinates far outside the image.
    clip: Rect,
    layers: Vec<LayerKey>,
    /// What each buffer is laid in; see [`slots_of`].
    paints: Vec<SlotPaint>,
    /// The buffer each layer, by position, fills.
    layer_slot: Vec<usize>,
    /// The outline each layer, by position, is drawn with: colour and width in pixels.
    frame_of: Vec<Option<([u8; 3], u32, LineStyle)>>,
    /// The highest layer position that has touched each buffer; the neutral and depth-cut
    /// buffers' are unused.
    rank: Vec<usize>,
    /// Set when the rasteriser panicked on a draw call.
    failed: bool,
    /// How the cells of the last grid fall on pixels.
    plan: Option<Plan>,
    /// Polygons up to this many pixels across are accumulated, not filled.
    accumulate_px: f64,
    /// Rectangles of up to this many pixels are blended directly, not given to the rasteriser.
    direct_rect_px: f64,
    /// Polygons filled by the rasteriser, and polygons added to the coverage buffer by area.
    filled: u64,
    blended: u64,
    accumulated: u64,
}

/// The box of a polygon that is a simple rectangle: once repeated points and collinear vertices
/// (a fragmented rectangle has plenty) are dropped, exactly four corners, every edge
/// axis-parallel and the area the box's. A path that goes back on itself keeps its turning
/// points, so it is not one (even-odd would leave part of it empty). `None` for any other.
fn rectangle_of(points: &[Point]) -> Option<Rect> {
    let mut corners: Vec<Point> = Vec::with_capacity(points.len());
    for &p in points {
        if corners.last() != Some(&p) {
            corners.push(p);
        }
    }
    if corners.len() > 1 && corners.first() == corners.last() {
        corners.pop();
    }
    // Drop the vertices that continue straight on.
    let n = corners.len();
    let straight = |a: Point, b: Point, c: Point| {
        let (d1, d2) = (
            (
                i128::from(b.x) - i128::from(a.x),
                i128::from(b.y) - i128::from(a.y),
            ),
            (
                i128::from(c.x) - i128::from(b.x),
                i128::from(c.y) - i128::from(b.y),
            ),
        );
        d1.0 * d2.1 - d1.1 * d2.0 == 0 && d1.0 * d2.0 + d1.1 * d2.1 > 0
    };
    let kept: Vec<Point> = (0..n)
        .filter(|&i| !straight(corners[(i + n - 1) % n], corners[i], corners[(i + 1) % n]))
        .map(|i| corners[i])
        .collect();
    if kept.len() != 4 {
        return None;
    }
    let mut twice: i128 = 0;
    for i in 0..4 {
        let (p, q) = (kept[i], kept[(i + 1) % 4]);
        if p.x != q.x && p.y != q.y {
            return None;
        }
        twice += i128::from(p.x) * i128::from(q.y) - i128::from(q.x) * i128::from(p.y);
    }
    let r = Rect::bounding(kept.iter().copied())?;
    let area = r.area() as i128;
    (area > 0 && twice.abs() == 2 * area).then_some(r)
}

/// Runs one rasteriser call; a panic inside it sets `failed` instead of unwinding further.
fn guard(failed: &mut bool, draw: impl FnOnce()) {
    if panic::catch_unwind(AssertUnwindSafe(draw)).is_err() {
        *failed = true;
    }
}

impl Canvas {
    /// `None` when the size is not one a pixmap can have. `layers` is the index's layer list and
    /// `summary_bytes` the memory the coverage buffers may hold.
    #[cfg(test)]
    pub fn new(
        width: u32,
        height: u32,
        window: Rect,
        background: [u8; 3],
        layers: Vec<LayerKey>,
        summary_bytes: usize,
    ) -> Option<Canvas> {
        let styles = LayerStyles::new(layers.len());
        Canvas::band(
            width,
            height,
            0..height,
            window,
            background,
            layers,
            &styles,
            summary_bytes,
        )
    }

    /// The rows `rows` of a `width` x `height` image of `window`: coordinates map to pixels as
    /// they do for the whole image. Which bands there are depends on the image size alone.
    /// `styles` gives each layer of `layers`, by position, its fill.
    #[allow(clippy::too_many_arguments)]
    pub fn band(
        width: u32,
        height: u32,
        rows: std::ops::Range<u32>,
        window: Rect,
        background: [u8; 3],
        layers: Vec<LayerKey>,
        styles: &LayerStyles,
        summary_bytes: usize,
    ) -> Option<Canvas> {
        if rows.start >= rows.end || rows.end > height {
            return None;
        }
        let (paints, layer_slot) = slots_of(styles);
        let mut pixmap = Pixmap::new(width, rows.end - rows.start)?;
        pixmap.fill(Color::from_rgba8(
            background[0],
            background[1],
            background[2],
            255,
        ));
        // Two pixels past the picture, or as far as the widest outline reaches if that is more:
        // a polygon is cut to this, and an outline drawn from the cut must not lose what reaches
        // into the picture from outside it.
        let reach = styles
            .iter()
            .filter(|s| s.frame.is_some())
            .map(|s| frame_reach(s.width))
            .max()
            .unwrap_or(0)
            .max(2);
        let grow = |extent: u64, pixels: u32| {
            let step = extent
                .div_ceil(u64::from(pixels))
                .saturating_mul(u64::from(reach))
                .max(2);
            i64::try_from(step).unwrap_or(i64::MAX)
        };
        let (mx, my) = (grow(window.width(), width), grow(window.height(), height));
        let clip = Rect {
            min: Point::new(
                window.min.x.saturating_sub(mx),
                window.min.y.saturating_sub(my),
            ),
            max: Point::new(
                window.max.x.saturating_add(mx),
                window.max.y.saturating_add(my),
            ),
        };
        Some(Canvas {
            pixmap,
            acc: Accumulator {
                columns: width.div_ceil(TILE),
                rows: (rows.end - rows.start).div_ceil(TILE),
                index: vec![Vec::new(); paints.len().div_ceil(LANES)],
                tiles: Vec::new(),
                limit: summary_bytes,
                over: false,
            },
            outlines: Vec::new(),
            window,
            full_height: height,
            first_row: rows.start,
            clip,
            layers,
            rank: vec![0; paints.len()],
            paints,
            layer_slot,
            frame_of: styles
                .iter()
                .map(|s| s.frame.map(|c| (c, s.width, s.line)))
                .collect(),
            failed: false,
            plan: None,
            accumulate_px: ACCUMULATE_PX,
            direct_rect_px: DIRECT_RECT_PX,
            filled: 0,
            blended: 0,
            accumulated: 0,
        })
    }

    fn x(&self, x: i64) -> f32 {
        let w = self.window.width() as f64;
        let px = (x as f64 - self.window.min.x as f64) * f64::from(self.pixmap.width()) / w;
        px as f32
    }

    fn y(&self, y: i64) -> f32 {
        let h = self.window.height() as f64;
        let up = (y as f64 - self.window.min.y as f64) * f64::from(self.full_height) / h;
        (f64::from(self.full_height) - up - f64::from(self.first_row)) as f32
    }

    /// The buffer of a layer: the one of its fill (see [`slots_of`]). The buffer is laid over the
    /// picture after the ones whose layers all come before the highest layer that has touched it,
    /// as polygons drawn layer by layer would stack.
    fn slot(&mut self, key: LayerKey) -> usize {
        let at = self.layers.iter().position(|&k| k == key).unwrap_or(0);
        let slot = self.layer_slot.get(at).copied().unwrap_or(0);
        self.rank[slot] = self.rank[slot].max(at);
        slot
    }

    /// The buffer of the neutral grey, and of a depth cut.
    fn neutral_slot(&self) -> usize {
        self.paints.len() - 2
    }

    fn depth_slot(&self) -> usize {
        self.paints.len() - 1
    }

    /// The stipple of `slot` as a picture to fill with, the colour at `alpha` where it is set and
    /// nothing where it is not; `None` for a solid fill.
    fn pattern(&self, slot: usize, alpha: f32) -> Option<Pixmap> {
        let paint = &self.paints[slot];
        let stipple = paint.stipple.as_ref()?;
        let mut pixmap = Pixmap::new(stipple.width(), stipple.height())?;
        let a = (alpha.clamp(0.0, 1.0) * 255.0).round() as u8;
        let pre = |v: u8| ((u16::from(v) * u16::from(a) + 127) / 255) as u8;
        let [r, g, b] = paint.colour;
        let on = PremultipliedColorU8::from_rgba(pre(r), pre(g), pre(b), a)?;
        let w = stipple.width();
        for (i, px) in pixmap.pixels_mut().iter_mut().enumerate() {
            let (x, y) = (i as u32 % w, i as u32 / w);
            if stipple.covers(x, y) {
                *px = on;
            }
        }
        Some(pixmap)
    }

    /// A paint of `slot`'s colour at `alpha`, through `pattern` (from [`Canvas::pattern`]) when
    /// its fill is stippled. The pattern is laid from the top left pixel of the whole picture.
    fn paint<'p>(&self, slot: usize, alpha: f32, pattern: Option<&'p Pixmap>) -> Paint<'p> {
        let mut paint = Paint::default();
        match pattern {
            Some(p) => {
                paint.shader = Pattern::new(
                    p.as_ref(),
                    SpreadMode::Repeat,
                    FilterQuality::Nearest,
                    1.0,
                    Transform::from_translate(0.0, -(self.first_row as f32)),
                );
            }
            None => {
                let [r, g, b] = self.paints[slot].colour;
                paint.set_color(
                    Color::from_rgba(
                        f32::from(r) / 255.0,
                        f32::from(g) / 255.0,
                        f32::from(b) / 255.0,
                        alpha.clamp(0.0, 1.0),
                    )
                    .unwrap_or(Color::BLACK),
                );
            }
        }
        paint.anti_alias = true;
        paint
    }

    /// Polygons of at most `px` pixels on a side are accumulated rather than filled; 0 fills every
    /// polygon.
    #[cfg(test)]
    pub fn set_accumulate_px(&mut self, px: f64) {
        self.accumulate_px = px;
    }

    /// Rectangles of up to `px` pixels in area are blended directly rather than filled; 0 fills
    /// them all.
    #[cfg(test)]
    pub fn set_direct_rect_px(&mut self, px: f64) {
        self.direct_rect_px = px;
    }

    /// Polygons given to the rasteriser so far.
    pub fn filled(&self) -> u64 {
        self.filled
    }

    /// Small rectangles blended straight into the picture so far.
    pub fn blended(&self) -> u64 {
        self.blended
    }

    /// Polygons added to the coverage buffer by area so far.
    pub fn accumulated(&self) -> u64 {
        self.accumulated
    }

    /// Draws every polygon of the batch, even-odd. Returns how many were drawn.
    pub fn shapes(&mut self, batch: &ShapeBatch) -> u64 {
        let slot = self.slot(batch.key);
        let pattern = self.pattern(slot, ALPHA);
        let paint = self.paint(slot, ALPHA, pattern.as_ref());
        let mut drawn = 0;
        for pair in batch.starts.windows(2) {
            let points = &batch.points[pair[0] as usize..pair[1] as usize];
            if points.len() < 3 {
                continue;
            }
            if self.accumulate(slot, points) {
                drawn += 1;
                continue;
            }
            let Some(points) = clip_polygon_to_rect(points, &self.clip) else {
                continue;
            };
            if let Some(r) = rectangle_of(&points) {
                let at = self.pixels_of(&r);
                if (at.2 - at.0) * (at.3 - at.1) <= self.direct_rect_px {
                    self.blend_rect(slot, at);
                    drawn += 1;
                    self.blended += 1;
                    continue;
                }
            }
            let mut pb = PathBuilder::new();
            for (i, p) in points.iter().enumerate() {
                let (x, y) = (self.x(p.x), self.y(p.y));
                if i == 0 {
                    pb.move_to(x, y);
                } else {
                    pb.line_to(x, y);
                }
            }
            pb.close();
            if let Some(path) = pb.finish() {
                guard(&mut self.failed, || {
                    self.pixmap.fill_path(
                        &path,
                        &paint,
                        FillRule::EvenOdd,
                        Transform::identity(),
                        None,
                    )
                });
                drawn += 1;
                self.filled += 1;
            }
        }
        drawn
    }

    /// Whether any layer is outlined.
    pub fn has_frames(&self) -> bool {
        self.frame_of.iter().any(Option::is_some)
    }

    /// Outlines every polygon of the batch its layer's style outlines: each one drawn as a polygon
    /// (one small enough to be accumulated is a summary and gets none) and at least
    /// [`OUTLINE_MIN_PX`](rectilis_index::style::OUTLINE_MIN_PX) across ([`outline_shown`]), in
    /// the frame colour at full
    /// strength, by the core's rules. Each edge's ends are placed on an eighth of a pixel
    /// ([`frame_end`]); a horizontal or vertical edge covers the whole pixels [`frame_pixels`]
    /// gives for it, and another is stroked the frame's width across, run on by half the width
    /// past each end ([`slanted_band`]), smoothed. A line style draws the pixels its pattern sets
    /// ([`dash_pixels`], [`dash_runs`]). An edge the cut to the picture made is not one of the
    /// polygon's and is left out ([`outline_edges`]). Called after [`Canvas::finish`], so the
    /// outlines lie over every fill. Returns how many polygons were outlined.
    pub fn frames(&mut self, batch: &ShapeBatch) -> u64 {
        let at = self.layers.iter().position(|&k| k == batch.key);
        let Some(([r, g, b], width, line)) =
            at.and_then(|i| self.frame_of.get(i).copied().flatten())
        else {
            return 0;
        };
        let mut paint = Paint::default();
        paint.set_color(Color::from_rgba8(r, g, b, 255));
        paint.anti_alias = true;
        let stroke = Stroke {
            width: width as f32,
            line_cap: tiny_skia::LineCap::Butt,
            ..Stroke::default()
        };
        let row = i64::from(self.first_row);
        let mut drawn = 0;
        for pair in batch.starts.windows(2) {
            let points = &batch.points[pair[0] as usize..pair[1] as usize];
            if points.len() < 3 || self.accumulates(points) || !outline_shown(self.longer(points)) {
                continue;
            }
            let Some(cut) = clip_polygon_to_rect(points, &self.clip) else {
                continue;
            };
            let edges: Vec<(Point, Point)> = outline_edges(&cut, &self.clip).collect();
            for (p, q) in edges {
                let (pa, pb) = (self.snapped(p), self.snapped(q));
                if let Some(px) = frame_pixels(pa, pb, width) {
                    for [x0, y0, x1, y1] in dash_pixels(line, px, pa[1] == pb[1]) {
                        self.cover([x0, y0 - row, x1, y1 - row], [r, g, b]);
                    }
                    continue;
                }
                let Some((from, to)) = slanted_band(pa, pb, width) else {
                    continue;
                };
                let at = |t: f64| {
                    (
                        (from[0] + t * (to[0] - from[0])) as f32,
                        (from[1] + t * (to[1] - from[1]) - row as f64) as f32,
                    )
                };
                for (t0, t1) in dash_runs(line, from, to) {
                    let (start, end) = (at(t0), at(t1));
                    let mut pb_ = PathBuilder::new();
                    pb_.move_to(start.0, start.1);
                    pb_.line_to(end.0, end.1);
                    if let Some(path) = pb_.finish() {
                        guard(&mut self.failed, || {
                            self.pixmap.stroke_path(
                                &path,
                                &paint,
                                &stroke,
                                Transform::identity(),
                                None,
                            )
                        });
                    }
                }
            }
            drawn += 1;
        }
        drawn
    }

    /// `p` in pixels of the whole picture from its top left, its ends placed as the core places an
    /// outline's ([`frame_end`]).
    fn snapped(&self, p: Point) -> [f64; 2] {
        let w = self.window.width() as f64;
        let h = self.window.height() as f64;
        let x = (p.x as f64 - self.window.min.x as f64) * f64::from(self.pixmap.width()) / w;
        let up = (p.y as f64 - self.window.min.y as f64) * f64::from(self.full_height) / h;
        let y = f64::from(self.full_height) - up;
        [frame_end(x), frame_end(y)]
    }

    /// Paints the pixels `[x0, y0, x1, y1)` of this band in `rgb`, at full strength.
    fn cover(&mut self, [x0, y0, x1, y1]: [i64; 4], rgb: [u8; 3]) {
        let (w, h) = (
            i64::from(self.pixmap.width()),
            i64::from(self.pixmap.height()),
        );
        let (x0, x1) = (x0.clamp(0, w), x1.clamp(0, w));
        let (y0, y1) = (y0.clamp(0, h), y1.clamp(0, h));
        let width = w as usize;
        let data = self.pixmap.data_mut();
        for y in y0..y1 {
            for x in x0..x1 {
                let at = (y as usize * width + x as usize) * 4;
                data[at..at + 3].copy_from_slice(&rgb);
            }
        }
    }

    /// The longer side of the box of `points`, in pixels of the picture.
    fn longer(&self, points: &[Point]) -> f64 {
        let (mut l, mut t) = (f64::INFINITY, f64::INFINITY);
        let (mut r, mut b) = (f64::NEG_INFINITY, f64::NEG_INFINITY);
        for p in points {
            let at = (f64::from(self.x(p.x)), f64::from(self.y(p.y)));
            l = l.min(at.0);
            r = r.max(at.0);
            t = t.min(at.1);
            b = b.max(at.1);
        }
        (r - l).max(b - t)
    }

    /// Whether a polygon is small enough to be accumulated rather than filled; see
    /// [`Canvas::accumulate`].
    fn accumulates(&self, points: &[Point]) -> bool {
        if self.accumulate_px <= 0.0 {
            return false;
        }
        let (mut l, mut t) = (f64::INFINITY, f64::INFINITY);
        let (mut r, mut b) = (f64::NEG_INFINITY, f64::NEG_INFINITY);
        for p in points {
            let at = (f64::from(self.x(p.x)), f64::from(self.y(p.y)));
            l = l.min(at.0);
            r = r.max(at.0);
            t = t.min(at.1);
            b = b.max(at.1);
        }
        r - l <= self.accumulate_px && b - t <= self.accumulate_px
    }

    /// Adds a polygon no bigger than `accumulate_px` to the buffer of `slot`, its area spread over
    /// the pixels its box meets in proportion to how much of the box each holds. `false` when the
    /// polygon is bigger (or has no area) and is left for the rasteriser.
    fn accumulate(&mut self, slot: usize, points: &[Point]) -> bool {
        if self.accumulate_px <= 0.0 {
            return false;
        }
        let (mut l, mut t) = (f64::INFINITY, f64::INFINITY);
        let (mut r, mut b) = (f64::NEG_INFINITY, f64::NEG_INFINITY);
        let (mut twice, mut prev) = (0.0f64, None::<(f64, f64)>);
        let first = points
            .first()
            .map(|p| (f64::from(self.x(p.x)), f64::from(self.y(p.y))));
        for p in points {
            let at = (f64::from(self.x(p.x)), f64::from(self.y(p.y)));
            l = l.min(at.0);
            r = r.max(at.0);
            t = t.min(at.1);
            b = b.max(at.1);
            if let Some(q) = prev {
                twice += q.0 * at.1 - at.0 * q.1;
            }
            prev = Some(at);
        }
        if let (Some(q), Some(f)) = (prev, first) {
            twice += q.0 * f.1 - f.0 * q.1;
        }
        let limit = self.accumulate_px;
        if !(r - l <= limit && b - t <= limit) {
            return false;
        }
        let area = twice.abs() / 2.0;
        let box_area = (r - l) * (b - t);
        if !(area > 0.0 && box_area > 0.0) {
            return false;
        }
        self.accumulated += 1;
        self.add(slot, (l, t, r, b), (area / box_area).min(1.0) as f32);
        true
    }

    /// Blends the colour of `slot` over the pixels of a box at the fill strength times the share
    /// of each pixel the box covers.
    fn blend_rect(&mut self, slot: usize, (l, t, r, b): (f64, f64, f64, f64)) {
        let (w, h) = (self.pixmap.width(), self.pixmap.height());
        let (wf, hf) = (f64::from(w), f64::from(h));
        if !(l.is_finite() && t.is_finite() && r.is_finite() && b.is_finite())
            || r <= 0.0
            || b <= 0.0
            || l >= wf
            || t >= hf
        {
            return;
        }
        let rgb = self.paints[slot].colour;
        let stipple = self.paints[slot].stipple.clone();
        let first_row = self.first_row;
        let (x0, y0) = (l.max(0.0).floor() as u32, t.max(0.0).floor() as u32);
        let (x1, y1) = (
            (r.min(wf).ceil() as u32).min(w),
            (b.min(hf).ceil() as u32).min(h),
        );
        let data = self.pixmap.data_mut();
        for py in y0..y1 {
            let oy = (b.min(f64::from(py) + 1.0) - t.max(f64::from(py))).max(0.0);
            for px in x0..x1 {
                if stipple
                    .as_ref()
                    .is_some_and(|s| !s.covers(px, first_row + py))
                {
                    continue;
                }
                let ox = (r.min(f64::from(px) + 1.0) - l.max(f64::from(px))).max(0.0);
                let a = ALPHA * (ox * oy) as f32;
                let at = ((py * w + px) * 4) as usize;
                for (c, v) in rgb.into_iter().enumerate() {
                    let under = f32::from(data[at + c]);
                    data[at + c] = (under + (f32::from(v) - under) * a).round() as u8;
                }
            }
        }
    }

    /// The box in pixels as `(left, top, right, bottom)`, y down.
    fn pixels_of(&self, r: &Rect) -> (f64, f64, f64, f64) {
        let (x0, x1) = (f64::from(self.x(r.min.x)), f64::from(self.x(r.max.x)));
        let (y0, y1) = (f64::from(self.y(r.max.y)), f64::from(self.y(r.min.y)));
        (x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1))
    }

    /// Adds `weight` times the share of each pixel the box covers to the buffer of `slot`.
    fn add(&mut self, slot: usize, (l, t, r, b): (f64, f64, f64, f64), weight: f32) {
        if self.acc.over {
            return;
        }
        let (w, h) = (
            f64::from(self.pixmap.width()),
            f64::from(self.pixmap.height()),
        );
        if !(l.is_finite() && t.is_finite() && r.is_finite() && b.is_finite())
            || r <= 0.0
            || b <= 0.0
            || l >= w
            || t >= h
            || r <= l
            || b <= t
            || weight <= 0.0
        {
            return;
        }
        let (x0, y0) = (l.max(0.0).floor() as u32, t.max(0.0).floor() as u32);
        let (x1, y1) = (
            (r.min(w).ceil() as u32).min(self.pixmap.width()),
            (b.min(h).ceil() as u32).min(self.pixmap.height()),
        );
        for ty in y0 / TILE..=(y1 - 1) / TILE {
            for tx in x0 / TILE..=(x1 - 1) / TILE {
                let Some(tile) = self.acc.tile(slot / LANES, tx, ty) else {
                    return;
                };
                let lane = slot % LANES;
                for py in (ty * TILE).max(y0)..((ty + 1) * TILE).min(y1) {
                    let oy = (b.min(f64::from(py) + 1.0) - t.max(f64::from(py))).max(0.0);
                    for px in (tx * TILE).max(x0)..((tx + 1) * TILE).min(x1) {
                        let ox = (r.min(f64::from(px) + 1.0) - l.max(f64::from(px))).max(0.0);
                        tile[((py - ty * TILE) * TILE + (px - tx * TILE)) as usize * LANES
                            + lane] += (ox * oy) as f32 * weight;
                    }
                }
            }
        }
    }

    /// Lays the coverage buffers over the picture, neutral first and then by colour, and empties
    /// them. A pixel is blended in `f32` and rounded once, and pixels do not depend on one
    /// another, so rows of tiles are shared between `threads` workers (0 is one per core) without
    /// changing the picture.
    fn composite(&mut self, threads: usize) {
        let tiles = std::mem::take(&mut self.acc.tiles);
        let groups = self.acc.index.len();
        let index = std::mem::replace(&mut self.acc.index, vec![Vec::new(); groups]);
        let columns = self.acc.columns;
        // The buffers in the order they are laid: the two that stand for content that was not
        // read (neutral, then the depth cut), and then the layers by the highest that touched
        // them. A depth cut is a lid over what the user chose not to open, so the shapes the top
        // cell draws itself are laid over it and stay readable (ADR 0003).
        let rank = &self.rank;
        let neutral = self.neutral_slot();
        let mut order: Vec<usize> = (0..self.paints.len()).collect();
        order.sort_by_key(|&slot| (usize::from(slot < neutral), rank[slot], slot));
        let paints = &self.paints;
        let first_row = self.first_row;
        let width = self.pixmap.width();
        let band_bytes = (width * TILE * 4) as usize;
        let bands =
            std::sync::Mutex::new(self.pixmap.data_mut().chunks_mut(band_bytes).enumerate());
        let workers = if threads == 0 {
            std::thread::available_parallelism().map_or(1, usize::from)
        } else {
            threads
        };
        let work = || {
            loop {
                let next = bands.lock().ok().and_then(|mut it| it.next());
                let Some((ty, rows)) = next else { return };
                composite_band(
                    rows, ty as u32, width, columns, &index, &tiles, &order, paints, first_row,
                );
            }
        };
        std::thread::scope(|scope| {
            for _ in 1..workers {
                scope.spawn(work);
            }
            work();
        });
    }

    /// The summary of shapes below the level of detail: the box, covered as much as `area` fills
    /// of it.
    pub fn density(&mut self, d: &Density) {
        let coverage = density_coverage(d);
        let slot = self.slot(d.key);
        let at = self.pixels_of(&d.bbox);
        self.add(slot, at, coverage);
    }

    /// A grid of coverage: for each of its layers, every cell with a value adds its share of the
    /// pixels it covers, at that fraction of full coverage, to the buffer of the layer (or the
    /// neutral one).
    pub fn grid(&mut self, g: &CoverageGrid) {
        let n = g.side as usize;
        if n == 0 || self.acc.over {
            return;
        }
        // How the cells fall on pixels is worked out once for every layer of the grid, and again
        // only when the next grid is somewhere else.
        if !matches!(&self.plan, Some(p) if p.bbox == g.bbox && p.side == g.side) {
            let (w, h) = (self.pixmap.width(), self.pixmap.height());
            let edge = |lo: i64, hi: i64, i: usize| {
                (i128::from(lo) + (i128::from(hi) - i128::from(lo)) * i as i128 / n as i128) as i64
            };
            let xs: Vec<f64> = (0..=n)
                .map(|i| f64::from(self.x(edge(g.bbox.min.x, g.bbox.max.x, i))))
                .collect();
            let ys: Vec<f64> = (0..=n)
                .map(|i| f64::from(self.y(edge(g.bbox.min.y, g.bbox.max.y, i))))
                .collect();
            self.plan = Some(Plan {
                bbox: g.bbox,
                side: g.side,
                cols: Strips::new(&xs, f64::from(w)),
                rows: Strips::new(&ys, f64::from(h)),
            });
        }
        for (k, layer) in g.layers.iter().enumerate() {
            if layer.cells.len() < n * n {
                continue;
            }
            let slot = layer.key.map_or(self.neutral_slot(), |key| self.slot(key));
            let Canvas { plan, acc, .. } = self;
            let Some(plan) = plan else { return };
            if !draw_layer(acc, plan, g, k, slot) {
                return;
            }
        }
    }

    /// A placement that was not descended into: the box in `cell_box_colour`, covered as much as
    /// `count × child_area` (or the node's own `area`) fills of it but never less than a quarter,
    /// so a sparse array still shows. A placement the user's own depth closed goes in its own
    /// colour at a flat strength instead, since it is a choice and not a density (ADR 0003). An
    /// outline follows when the box spans several pixels: for a depth cut always, otherwise for a
    /// single copy.
    pub fn cell_box(&mut self, b: &CellBox) {
        // Placements that take no area (cells with no geometry) leave nothing to show.
        let Some(coverage) = cell_box_coverage(b) else {
            return;
        };
        let colour = cell_box_colour(b);
        // Which buffer, asked of the reason rather than of the colour: two colours that happened
        // to be equal would otherwise collapse the two buffers into one.
        let slot = if b.cut == Cut::Depth {
            self.depth_slot()
        } else {
            self.neutral_slot()
        };
        let at = self.pixels_of(&b.bbox);
        self.add(slot, at, coverage);
        let (l, t, r, bt) = at;
        if cell_box_outlined(b, r - l, bt - t) {
            let snapped = tiny_skia::Rect::from_ltrb(
                l.floor() as f32 + 0.5,
                t.floor() as f32 + 0.5,
                r.ceil() as f32 - 0.5,
                bt.ceil() as f32 - 0.5,
            );
            if let Some(snapped) = snapped {
                self.outlines.push((snapped, colour));
            }
        }
    }

    /// Whether the coverage buffers needed more memory than they were given; the picture is then
    /// incomplete and must not be used.
    pub fn over_budget(&self) -> bool {
        self.acc.over
    }

    /// Composites the summaries and draws the outlines; call once, after the last result.
    pub fn finish(&mut self, threads: usize) {
        self.composite(threads);
        let stroke = Stroke {
            width: 1.0,
            ..Stroke::default()
        };
        for (rect, [r, g, b]) in std::mem::take(&mut self.outlines) {
            let mut line = Paint::default();
            line.set_color(Color::from_rgba8(r, g, b, 255));
            guard(&mut self.failed, || {
                self.pixmap.stroke_path(
                    &PathBuilder::from_rect(rect),
                    &line,
                    &stroke,
                    Transform::identity(),
                    None,
                )
            });
        }
    }

    /// Every pixel drawn so far taken `strength` of the way towards `to`, as a picture is dimmed
    /// ([`blend`](crate::annotate::blend)); call after [`finish`](Self::finish), and what is drawn
    /// next is drawn over the dimmed picture.
    pub fn dim(&mut self, to: [u8; 3], strength: f32) {
        for px in self.pixmap.data_mut().as_chunks_mut::<4>().0 {
            crate::annotate::blend(&mut px[..3], to, strength);
        }
    }

    /// Whether the rasteriser panicked on any call; the image is then not to be trusted.
    pub fn failed(&self) -> bool {
        self.failed
    }

    /// The canvas's pixels as 8-bit RGB rows (every pixel is opaque: the background is).
    pub fn rgb(&self) -> Vec<u8> {
        let (pixels, _) = self.pixmap.data().as_chunks::<4>();
        pixels.iter().flat_map(|p| [p[0], p[1], p[2]]).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(layer: u64) -> LayerKey {
        LayerKey { layer, datatype: 0 }
    }

    fn rect(x0: i64, y0: i64, x1: i64, y1: i64) -> Rect {
        Rect {
            min: Point::new(x0, y0),
            max: Point::new(x1, y1),
        }
    }

    /// A 100 x 100 pixel canvas over a 100 x 100 window with black background, so a database unit
    /// is a pixel and y runs up.
    fn canvas(limit: usize) -> Canvas {
        Canvas::new(
            100,
            100,
            rect(0, 0, 100, 100),
            [0, 0, 0],
            vec![key(1), key(2)],
            limit,
        )
        .unwrap()
    }

    fn rgb(c: &Canvas, x: u32, y: u32) -> [u8; 3] {
        let p = c.pixmap.pixel(x, y).unwrap();
        [p.red(), p.green(), p.blue()]
    }

    fn density(layer: u64, bbox: Rect, area: u64) -> Density {
        Density {
            key: key(layer),
            bbox,
            count: 1,
            area,
        }
    }

    /// The colour a pixel of layer 0's colour takes at `share` of full coverage.
    fn tint(slot: usize, share: f32) -> [u8; 3] {
        rectilis_index::style::default_colour(slot)
            .map(|v| (f32::from(v) * ALPHA * share).round() as u8)
    }

    #[test]
    fn a_full_density_tints_its_pixels_at_the_fill_strength() {
        let mut c = canvas(1 << 20);
        c.density(&density(1, rect(10, 10, 20, 20), 100));
        c.finish(1);
        // y is flipped: units 10..20 are pixel rows 80..90.
        assert_eq!(rgb(&c, 15, 85), tint(0, 1.0));
        assert_eq!(rgb(&c, 9, 85), [0, 0, 0]);
        assert_eq!(rgb(&c, 15, 79), [0, 0, 0]);
        assert_eq!(rgb(&c, 20, 85), [0, 0, 0]);
    }

    #[test]
    fn coverage_scales_with_the_share_of_the_box_filled() {
        let mut c = canvas(1 << 20);
        c.density(&density(2, rect(0, 0, 10, 10), 25));
        c.finish(1);
        assert_eq!(rgb(&c, 5, 95), tint(1, 0.25));
    }

    /// A canvas of 100 pixels over 200 units: a database unit is half a pixel.
    fn coarse() -> Canvas {
        Canvas::new(
            100,
            100,
            rect(0, 0, 200, 200),
            [0, 0, 0],
            vec![key(1)],
            1 << 20,
        )
        .unwrap()
    }

    #[test]
    fn a_box_smaller_than_a_pixel_tints_its_share() {
        let mut c = coarse();
        // One unit square is a quarter of a pixel; the pixel above y = 200 - 2 is row 99.
        c.density(&density(1, rect(0, 0, 1, 1), 1));
        c.finish(1);
        assert_eq!(rgb(&c, 0, 99), tint(0, 0.25));
        assert_eq!(rgb(&c, 1, 99), [0, 0, 0]);
    }

    #[test]
    fn boxes_sharing_a_pixel_add_up_and_cap_at_one() {
        let mut c = coarse();
        for (x, y) in [(0, 0), (1, 0), (0, 1)] {
            c.density(&density(1, rect(x, y, x + 1, y + 1), 1));
        }
        c.finish(1);
        assert_eq!(rgb(&c, 0, 99), tint(0, 0.75));
        let mut c = coarse();
        for (x, y) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
            c.density(&density(1, rect(x, y, x + 1, y + 1), 1));
        }
        c.density(&density(1, rect(0, 0, 2, 2), 4));
        c.finish(1);
        assert_eq!(rgb(&c, 0, 99), tint(0, 1.0), "coverage above one is one");
    }

    #[test]
    fn a_neutral_box_is_never_fainter_than_a_quarter() {
        let mut c = canvas(1 << 20);
        let b = CellBox {
            cell: rectilis_index::model::CellId(0),
            bbox: rect(0, 0, 50, 50),
            count: 1,
            area: None,
            child_area: 1,
            // These tests are about the shading of a summary, which the reason never changes.
            cut: rectilis_index::query::Cut::Detail,
        };
        c.cell_box(&b);
        c.finish(1);
        let want = NEUTRAL.map(|v| (f32::from(v) * ALPHA * 0.25).round() as u8);
        assert_eq!(rgb(&c, 10, 90), want);
        assert_eq!(rgb(&c, 60, 90), [0, 0, 0]);
    }

    #[test]
    fn a_node_box_is_shaded_by_its_own_area() {
        let mut c = canvas(1 << 20);
        let b = CellBox {
            cell: rectilis_index::model::CellId(0),
            bbox: rect(0, 0, 50, 50),
            count: 40,
            area: Some(2_000),
            child_area: 0,
            cut: rectilis_index::query::Cut::Detail,
        };
        c.cell_box(&b);
        c.finish(1);
        let want = NEUTRAL.map(|v| (f32::from(v) * ALPHA * 0.8).round() as u8);
        assert_eq!(rgb(&c, 10, 90), want);
    }

    fn cell_box_of(cut: rectilis_index::query::Cut, bbox: Rect, count: u64) -> CellBox {
        CellBox {
            cell: rectilis_index::model::CellId(0),
            bbox,
            count,
            area: None,
            child_area: 1,
            cut,
        }
    }

    /// The blend of `colour` at `share` of full coverage onto black.
    fn wash(colour: [u8; 3], share: f32) -> [u8; 3] {
        colour.map(|v| (f32::from(v) * ALPHA * share).round() as u8)
    }

    #[test]
    fn a_depth_cut_is_washed_in_its_own_colour_at_a_flat_strength() {
        use rectilis_index::style::{DEPTH_CUT, DEPTH_CUT_COVERAGE};
        let mut c = canvas(1 << 20);
        c.cell_box(&cell_box_of(
            rectilis_index::query::Cut::Depth,
            rect(0, 0, 50, 50),
            1,
        ));
        c.finish(1);
        assert_eq!(rgb(&c, 10, 90), wash(DEPTH_CUT, DEPTH_CUT_COVERAGE));
        assert_ne!(rgb(&c, 10, 90), wash(NEUTRAL, DEPTH_CUT_COVERAGE));
    }

    /// The two reasons are separate buffers, so a pixel both cover is the one laid over the
    /// other, not one buffer's colour at the summed coverage. Sharing a buffer would give the
    /// neutral colour at a higher coverage, which is the colour a denser summary already has:
    /// the reader could not tell a covered depth cut from a dense summary.
    #[test]
    fn a_depth_cut_over_a_summary_keeps_both_colours() {
        use rectilis_index::style::{DEPTH_CUT, DEPTH_CUT_COVERAGE};
        let mut c = canvas(1 << 20);
        let b = rect(0, 0, 50, 50);
        c.cell_box(&cell_box_of(rectilis_index::query::Cut::Detail, b, 2));
        c.cell_box(&cell_box_of(rectilis_index::query::Cut::Depth, b, 1));
        c.finish(1);
        // The summary's own coverage first (2 copies of 1 unit in a 2,500 unit box, floored),
        // then the depth cut's flat wash over it.
        let under = wash(NEUTRAL, rectilis_index::style::MIN_CELLBOX_ALPHA / ALPHA);
        let mut want = [0f32; 3];
        for (w, u) in want.iter_mut().zip(under) {
            *w = f32::from(u);
        }
        for (w, d) in want.iter_mut().zip(DEPTH_CUT) {
            *w += (f32::from(d) - *w) * ALPHA * DEPTH_CUT_COVERAGE;
        }
        let want = want.map(|v| v.round() as u8);
        assert_eq!(rgb(&c, 10, 90), want);
        let shared = wash(
            NEUTRAL,
            (rectilis_index::style::MIN_CELLBOX_ALPHA / ALPHA) * 2.0,
        );
        assert_ne!(rgb(&c, 10, 90), shared, "one buffer would give this");
    }

    #[test]
    fn the_outline_of_a_depth_cut_is_drawn_in_the_depth_cut_colour() {
        use rectilis_index::style::DEPTH_CUT;
        let mut c = canvas(1 << 20);
        c.cell_box(&cell_box_of(
            rectilis_index::query::Cut::Depth,
            rect(0, 0, 50, 50),
            1,
        ));
        c.finish(1);
        // The outline is opaque along the box's own edge (a corner pixel is antialiased, so the
        // middle of an edge is what is asserted); the fill inside it is only the faint wash.
        assert_eq!(rgb(&c, 25, 99), DEPTH_CUT);
        assert_ne!(rgb(&c, 25, 99), NEUTRAL);
        assert_eq!(
            rgb(&c, 25, 75),
            wash(DEPTH_CUT, rectilis_index::style::DEPTH_CUT_COVERAGE)
        );
    }

    /// An array the depth closed is one closed region, so it keeps the outline a summarised array
    /// does not get.
    #[test]
    fn an_array_closed_by_the_depth_still_gets_its_outline() {
        use rectilis_index::style::DEPTH_CUT;
        let mut c = canvas(1 << 20);
        c.cell_box(&cell_box_of(
            rectilis_index::query::Cut::Depth,
            rect(0, 0, 50, 50),
            9,
        ));
        c.finish(1);
        assert_eq!(rgb(&c, 25, 99), DEPTH_CUT);
        let mut c = canvas(1 << 20);
        c.cell_box(&cell_box_of(
            rectilis_index::query::Cut::Detail,
            rect(0, 0, 50, 50),
            9,
        ));
        c.finish(1);
        // The same array as a summary has no outline at all: its edge is the faint wash.
        assert_eq!(
            rgb(&c, 25, 99),
            wash(NEUTRAL, rectilis_index::style::MIN_CELLBOX_ALPHA / ALPHA)
        );
    }

    #[test]
    fn a_node_box_with_no_area_draws_nothing() {
        let mut c = canvas(1 << 20);
        let b = CellBox {
            cell: rectilis_index::model::CellId(0),
            bbox: rect(0, 0, 50, 50),
            count: 9,
            area: Some(0),
            child_area: 0,
            cut: rectilis_index::query::Cut::Detail,
        };
        c.cell_box(&b);
        c.finish(1);
        assert_eq!(rgb(&c, 10, 90), [0, 0, 0]);
    }

    #[test]
    fn boxes_outside_the_window_or_degenerate_draw_nothing() {
        let mut c = canvas(1 << 20);
        c.density(&density(1, rect(200, 200, 300, 300), 100));
        c.density(&density(1, rect(-300, -300, -200, -200), 100));
        c.density(&density(1, rect(10, 10, 10, 20), 0));
        c.density(&density(
            1,
            rect(i64::MIN, i64::MIN, i64::MAX, i64::MAX),
            u64::MAX,
        ));
        c.finish(1);
        assert!(!c.failed());
        // The huge box covers everything, at its tiny coverage.
        assert_eq!(rgb(&c, 5, 5), [0, 0, 0]);
    }

    #[test]
    fn the_picture_does_not_depend_on_the_memory_given_to_the_buffers() {
        // Two half-covering densities of one colour over one pixel, then more elsewhere: a flush
        // between them would blend the pixel twice (reviewer's proof: [138,15,45] against
        // [117,13,39]).
        let items = [
            density(1, rect(10, 10, 20, 20), 50),
            density(1, rect(10, 10, 20, 20), 50),
            density(2, rect(40, 40, 60, 60), 400),
            density(1, rect(70, 70, 80, 80), 100),
        ];
        // Room for the four tiles touched (one group of buffers each) and a couple more, and
        // plenty.
        let mut roomy = canvas(1 << 30);
        let mut tight = canvas(6 * COVERAGE_TILE_BYTES as usize);
        let mut starved = canvas(0);
        for d in &items {
            roomy.density(d);
            tight.density(d);
            starved.density(d);
        }
        roomy.finish(1);
        tight.finish(1);
        for y in 0..100 {
            for x in 0..100 {
                assert_eq!(rgb(&roomy, x, y), rgb(&tight, x, y), "({x}, {y})");
            }
        }
        assert_eq!(rgb(&roomy, 15, 85), tint(0, 1.0));
        assert!(!roomy.over_budget() && !tight.over_budget() && starved.over_budget());
    }

    /// One layer's polygons, each given as its corners.
    fn batch(layer: u64, polygons: &[&[(i64, i64)]]) -> ShapeBatch {
        let mut b = ShapeBatch {
            key: key(layer),
            starts: vec![0],
            points: Vec::new(),
        };
        for p in polygons {
            b.points.extend(p.iter().map(|&(x, y)| Point::new(x, y)));
            b.starts.push(b.points.len() as u32);
        }
        b
    }

    fn square(x0: i64, y0: i64, x1: i64, y1: i64) -> [(i64, i64); 4] {
        [(x0, y0), (x1, y0), (x1, y1), (x0, y1)]
    }

    #[test]
    fn a_shape_of_a_pixel_or_two_is_accumulated_and_a_bigger_rectangle_blended() {
        let mut c = canvas(1 << 20);
        let small = square(10, 10, 12, 11);
        let big = square(30, 30, 33, 34);
        assert_eq!(c.shapes(&batch(1, &[&small, &big, &small])), 3);
        // The big one is a rectangle of a dozen pixels: painted directly, not given to tiny-skia.
        assert_eq!((c.filled(), c.blended(), c.accumulated()), (0, 1, 2));
        c.finish(1);
        assert_eq!(rgb(&c, 10, 89), tint(0, 1.0));
        assert_eq!(rgb(&c, 11, 89), tint(0, 1.0));
        assert_eq!(rgb(&c, 12, 89), [0, 0, 0]);
        assert_eq!(rgb(&c, 31, 68), tint(0, 1.0));
    }

    #[test]
    fn an_accumulated_shape_looks_like_a_filled_one() {
        // A quarter-pixel offset in both axes, so the edges cut pixels.
        let shape = [(1, 1), (3, 1), (3, 2), (1, 2)];
        let (mut filled, mut summed) = (coarse(), coarse());
        filled.set_accumulate_px(0.0);
        filled.set_direct_rect_px(0.0);
        for c in [&mut filled, &mut summed] {
            assert_eq!(c.shapes(&batch(1, &[&shape])), 1);
        }
        assert_eq!((filled.filled(), filled.accumulated()), (1, 0));
        assert_eq!((summed.filled(), summed.accumulated()), (0, 1));
        filled.finish(1);
        summed.finish(1);
        for y in 0..100 {
            for x in 0..100 {
                let (a, b) = (rgb(&filled, x, y), rgb(&summed, x, y));
                for k in 0..3 {
                    assert!(a[k].abs_diff(b[k]) <= 1, "({x}, {y}): {a:?} against {b:?}");
                }
            }
        }
    }

    #[test]
    fn an_accumulated_polygon_adds_its_own_area_not_its_box() {
        let mut c = canvas(1 << 20);
        // Half of a 2 x 2 box: each of the four pixels gets a half.
        c.shapes(&batch(1, &[&[(10, 10), (12, 10), (10, 12)]]));
        assert_eq!(c.accumulated(), 1);
        c.finish(1);
        for (x, y) in [(10, 89), (11, 89), (10, 88), (11, 88)] {
            assert_eq!(rgb(&c, x, y), tint(0, 0.5), "({x}, {y})");
        }
    }

    #[test]
    fn accumulated_shapes_add_up_and_cap_at_one() {
        let mut c = canvas(1 << 20);
        let one = square(10, 10, 11, 11);
        c.shapes(&batch(1, &[&one, &one, &one]));
        c.finish(1);
        assert_eq!(rgb(&c, 10, 89), tint(0, 1.0));
    }

    #[test]
    fn accumulated_shapes_draw_nothing_outside_the_image_and_use_the_memory_limit() {
        let mut c = canvas(1 << 20);
        c.shapes(&batch(
            1,
            &[&square(500, 500, 501, 501), &square(-9, 5, -8, 6)],
        ));
        c.finish(1);
        assert!(!c.over_budget());
        assert_eq!(rgb(&c, 5, 5), [0, 0, 0]);
        let mut starved = canvas(0);
        starved.shapes(&batch(1, &[&square(10, 10, 11, 11)]));
        assert!(starved.over_budget());
    }

    #[test]
    fn a_rectangle_blended_directly_looks_like_one_filled_by_the_rasteriser() {
        // Edges that cut pixels (the canvas is two units to a pixel here), two overlapping
        // rectangles of one colour and one of another, and a rectangle given as five points.
        let polygons: [&[(i64, i64)]; 4] = [
            &[(11, 21), (47, 21), (47, 38), (11, 38)],
            &[(30, 30), (62, 30), (62, 55), (30, 55)],
            &[(70, 70), (91, 70), (91, 83), (70, 83), (70, 70)],
            &[(5, 5), (6, 5), (6, 6), (5, 6)],
        ];
        let (mut direct, mut filled) = (coarse(), coarse());
        filled.set_direct_rect_px(0.0);
        filled.set_accumulate_px(0.0);
        direct.set_accumulate_px(0.0);
        for c in [&mut direct, &mut filled] {
            c.shapes(&batch(1, &polygons[..2]));
            c.shapes(&batch(2, &polygons[2..]));
        }
        assert_eq!((direct.filled(), direct.blended()), (0, 4));
        direct.finish(1);
        filled.finish(1);
        let mut worst = 0;
        for y in 0..100 {
            for x in 0..100 {
                let (a, b) = (rgb(&direct, x, y), rgb(&filled, x, y));
                for k in 0..3 {
                    worst = worst.max(a[k].abs_diff(b[k]));
                }
            }
        }
        // The rasteriser takes the share of an edge pixel in steps; the blend takes it exactly
        // (see `blending_stays_close_to_the_rasteriser_at_any_scale` for edges anywhere).
        assert!(worst <= 12, "{worst}");
    }

    #[test]
    fn a_big_rectangle_and_a_slanted_polygon_still_go_to_the_rasteriser() {
        let mut c = canvas(1 << 20);
        c.shapes(&batch(1, &[&square(10, 10, 40, 40)]));
        c.shapes(&batch(1, &[&[(50, 50), (70, 50), (60, 62)]]));
        assert_eq!((c.filled(), c.accumulated()), (2, 0));
        c.finish(1);
        assert_eq!(rgb(&c, 20, 70), tint(0, 1.0));
    }

    #[test]
    fn a_path_that_doubles_back_is_not_painted_as_a_rectangle() {
        // Twice round half a box, with a zero-area spike out to the other side: even-odd fill
        // leaves it empty, so it goes to the rasteriser and the box is not painted.
        let spike: &[(i64, i64)] = &[
            (20, 20),
            (60, 20),
            (40, 20),
            (40, 60),
            (20, 60),
            (20, 20),
            (40, 20),
            (40, 60),
            (20, 60),
        ];
        let mut c = canvas(1 << 20);
        c.shapes(&batch(1, &[spike]));
        assert_eq!(c.blended(), 0);
        c.finish(1);
        assert_eq!(rgb(&c, 50, 60), [0, 0, 0]);
        // A rectangle with repeated and collinear points still is one.
        let mut c = canvas(1 << 20);
        c.shapes(&batch(
            1,
            &[&[
                (20, 20),
                (30, 20),
                (30, 20),
                (40, 20),
                (40, 30),
                (20, 30),
                (20, 25),
            ]],
        ));
        assert_eq!(c.blended(), 1);
    }

    #[test]
    fn blending_stays_close_to_the_rasteriser_at_any_scale() {
        // 237 units over 100 pixels, so edges fall anywhere in a pixel, and four hundred
        // overlapping rectangles of one colour.
        let window = rect(0, 0, 237, 237);
        let make = || Canvas::new(100, 100, window, [0, 0, 0], vec![key(1)], 1 << 24).unwrap();
        let (mut direct, mut filled) = (make(), make());
        filled.set_direct_rect_px(0.0);
        filled.set_accumulate_px(0.0);
        direct.set_accumulate_px(0.0);
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = |m: i64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % m as u64) as i64
        };
        let polygons: Vec<[(i64, i64); 4]> = (0..400)
            .map(|_| {
                let (x, y) = (next(200), next(200));
                square(x, y, x + 3 + next(30), y + 3 + next(30))
            })
            .collect();
        let refs: Vec<&[(i64, i64)]> = polygons.iter().map(|p| &p[..]).collect();
        for c in [&mut direct, &mut filled] {
            c.shapes(&batch(1, &refs));
            c.finish(1);
        }
        let (mut worst, mut total) = (0u32, 0u64);
        for y in 0..100 {
            for x in 0..100 {
                let (a, b) = (rgb(&direct, x, y), rgb(&filled, x, y));
                for k in 0..3 {
                    let d = u32::from(a[k].abs_diff(b[k]));
                    worst = worst.max(d);
                    total += u64::from(d);
                }
            }
        }
        // tiny-skia takes an edge pixel's share in steps and each shape rounds on its own, so
        // overlapping edges differ by tens of levels of 255 and the mean stays small.
        assert!(worst <= 45, "{worst}");
        assert!(total as f64 / 30_000.0 < 3.0, "{}", total as f64 / 30_000.0);
    }

    /// A canvas of 100 x 100 pixels over 100 x 100 units drawing layers 1 and 2 with `styles`.
    fn styled(styles: &LayerStyles, rows: std::ops::Range<u32>) -> Canvas {
        Canvas::band(
            100,
            100,
            rows,
            rect(0, 0, 100, 100),
            [0, 0, 0],
            vec![key(1), key(2)],
            styles,
            1 << 20,
        )
        .unwrap()
    }

    fn user(f: impl FnOnce(&mut rectilis_index::style::UserStyles)) -> LayerStyles {
        let mut u = rectilis_index::style::UserStyles::default();
        f(&mut u);
        LayerStyles::for_layers(&[key(1), key(2)], &[], &u)
    }

    /// A layer given a colour is drawn in it, by every path a polygon takes: a rectangle blended
    /// directly, one filled by the rasteriser and one accumulated as a summary.
    #[test]
    fn a_layer_is_filled_in_the_colour_its_style_gives() {
        let styles = user(|u| u.set_colour(key(2), [200, 100, 0]));
        let want = [200, 100, 0].map(|v: u8| (f32::from(v) * ALPHA).round() as u8);
        for (direct, accumulate) in [(DIRECT_RECT_PX, ACCUMULATE_PX), (0.0, 0.0)] {
            let mut c = styled(&styles, 0..100);
            c.set_direct_rect_px(direct);
            c.set_accumulate_px(accumulate);
            c.shapes(&batch(
                2,
                &[&square(10, 10, 30, 30), &square(50, 50, 51, 51)],
            ));
            c.finish(1);
            assert_eq!(rgb(&c, 20, 80), want, "direct {direct}");
            assert_eq!(rgb(&c, 50, 49), want, "accumulate {accumulate}");
        }
        // Layer 1 keeps its default.
        let mut c = styled(&styles, 0..100);
        c.shapes(&batch(1, &[&square(10, 10, 30, 30)]));
        c.finish(1);
        assert_eq!(rgb(&c, 20, 80), tint(0, 1.0));
    }

    /// A stipple leaves the pixels its bitmap does not set, laid from the top left pixel of the
    /// whole picture: a band that starts lower down lays it as the whole picture does.
    #[test]
    fn a_stipple_is_laid_from_the_pictures_top_left_in_every_band() {
        let checker = rectilis_index::style::builtin_stipple(3).unwrap();
        let mut u = rectilis_index::style::UserStyles::default();
        let mut t = rectilis_index::style::LayerTable::default();
        t.tabs.push(rectilis_index::style::Tab {
            name: None,
            nodes: vec![rectilis_index::style::Node {
                look: rectilis_index::style::LayerLook {
                    key: Some(key(1)),
                    stipple: Some(rectilis_index::style::StippleId::Builtin(3)),
                    ..Default::default()
                },
                members: vec![],
            }],
        });
        u.apply_table(&t);
        let styles = LayerStyles::for_layers(&[key(1), key(2)], &[], &u);
        assert_eq!(styles.get(0).unwrap().stipple, checker);
        let lit = tint(0, 1.0);
        for (direct, accumulate) in [(DIRECT_RECT_PX, ACCUMULATE_PX), (0.0, 0.0)] {
            for first in [0u32, 37] {
                let mut c = styled(&styles, first..100);
                c.set_direct_rect_px(direct);
                c.set_accumulate_px(accumulate);
                // Rows 40..60 of the picture, and a pixel-sized square at row 20, column 70.
                c.shapes(&batch(
                    1,
                    &[&square(10, 40, 30, 60), &square(70, 79, 71, 80)],
                ));
                c.density(&density(1, rect(80, 40, 90, 60), 200));
                c.finish(1);
                let pixels = [
                    (20u32, 45u32),
                    (21, 45),
                    (20, 46),
                    (85, 50),
                    (85, 51),
                    (70, 20),
                ];
                for (x, y) in pixels.into_iter().filter(|&(_, y)| y >= first) {
                    let want = if checker.covers(x, y) { lit } else { [0, 0, 0] };
                    assert_eq!(rgb(&c, x, y - first), want, "({x}, {y}) from row {first}");
                }
            }
        }
    }

    /// An outline is drawn over every fill in the frame colour at full strength, along the
    /// polygon's own edges; a polygon small enough to be a summary has none, and neither has a
    /// layer whose style gives no frame.
    #[test]
    fn an_outline_lies_over_the_fills_along_the_polygons_edges() {
        let mut u = rectilis_index::style::UserStyles::default();
        let mut t = rectilis_index::style::LayerTable::default();
        t.tabs.push(rectilis_index::style::Tab {
            name: None,
            nodes: vec![rectilis_index::style::Node {
                look: rectilis_index::style::LayerLook {
                    key: Some(key(1)),
                    frame: Some([0, 255, 0]),
                    width: Some(2),
                    ..Default::default()
                },
                members: vec![],
            }],
        });
        u.apply_table(&t);
        let styles = LayerStyles::for_layers(&[key(1), key(2)], &[], &u);
        let mut c = styled(&styles, 0..100);
        assert!(c.has_frames());
        let framed = batch(1, &[&square(10, 10, 40, 40), &square(70, 70, 71, 71)]);
        c.shapes(&framed);
        // Layer 2 over it, after: the outline still lies over its fill.
        c.shapes(&batch(2, &[&square(30, 10, 60, 40)]));
        c.finish(1);
        assert_eq!(c.frames(&framed), 1, "the pixel-sized square is a summary");
        assert_eq!(c.frames(&batch(2, &[&square(30, 10, 60, 40)])), 0);
        // The left edge at x = 10 is two pixels wide, centred on it: columns 9 and 10.
        assert_eq!(rgb(&c, 9, 75), [0, 255, 0]);
        assert_eq!(rgb(&c, 10, 75), [0, 255, 0]);
        assert_ne!(rgb(&c, 12, 75), [0, 255, 0]);
        // The right edge at x = 40, under layer 2's fill, is still green.
        assert_eq!(rgb(&c, 40, 75), [0, 255, 0]);
        // No outline round the summary.
        assert_ne!(rgb(&c, 69, 29), [0, 255, 0]);
        // A square three pixels across is filled and not outlined; one of four is outlined.
        assert_eq!(c.frames(&batch(1, &[&square(80, 10, 83, 13)])), 0);
        assert_eq!(c.frames(&batch(1, &[&square(80, 20, 84, 24)])), 1);
    }
}
