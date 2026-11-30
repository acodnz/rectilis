// SPDX-License-Identifier: MIT OR Apache-2.0
//! Tile scenes: the query events of one tile turned into what the GPU draws. The rules are
//! `rectilis render`'s (see the module doc of `crates/rectilis-cli/src/raster.rs`), with the pixel
//! grid of a 256 x 256 tile and y up.
//!
//! - Polygons are drawn in the order they arrive, each cut to the tile grown by one pixel, or by as
//!   far as the widest outline reaches when a layer is outlined ([`SlotTable::reach`]). Their
//!   vertices snap to 1/8 pixel, and repeated and collinear points are dropped. A rectangle
//!   becomes two triangles; any other polygon goes through `lyon_tessellation`, even-odd.
//! - A polygon no more than [`ACCUMULATE_PX`] across has no edge worth drawing: it goes to the
//!   coverage of its layer by exact area.
//! - A `Density`, a `CellBox` and a `CoverageGrid` are summaries of many shapes and are never
//!   drawn one by one, whatever their number. Each adds to a per-pixel coverage buffer, one for
//!   each of the first [`MAX_SCENE_SLOTS`] layers a tile sees (in arrival order) and one neutral, held as blocks of 32 x 32
//!   pixels that exist only where something was added. The summaries of further layers are drawn
//!   as rectangles at the strength they would have had. A summary that falls only in the pixel of
//!   margin past the tile (see below) takes one of those slots like any other, so it can change
//!   which layers a tile sees first under the cap; the choice is still a function of the events.
//! - Coverage is summed in `f32` and stored as a byte (0 to 255 is 0 to full), a pixel's blocks
//!   ordered neutral first and then by slot, so the scene does not depend on anything but the
//!   events and the order they came in.
//! - The coverage grid reaches one pixel past the tile on every side (blocks `-1` and `8`), so that
//!   the renderer can resample a pixel at a fractional camera position from the neighbouring tile's
//!   pixels too, and so that a pixel on the tile's edge, which is only partly inside it, is covered
//!   at all its multisamples. A block that is empty but borders a block with content at its edge
//!   is kept, empty, for the same reason (a footprint that spills in reaches it).
//!
//! - A repeated shape (`QueryEvent::Repeated`) is stored once with an [`InstanceRun`] and drawn
//!   instanced, when that gives exactly the pixels its copies would: its edges run along the axes
//!   (so cutting a copy to the tile changes no pixel the tile owns), the copies are whole eighths
//!   of a pixel apart (so each copy snaps as the first one does), it is more than
//!   [`ACCUMULATE_PX`] and at most a tile across, and the scene has room under
//!   [`MAX_SCENE_RUNS`] and [`MAX_SCENE_INSTANCES`]. Any other repeated shape is drawn as its
//!   copies, one by one, and the scene is then the one the expanded copies make. A run is drawn
//!   where its copies would have been among the polygons, so the order of blending is kept.
//! - The polygons of an outlined layer keep their edges for the outline ([`FrameEdge`]), each with
//!   the size of its polygon's box, so that the renderer leaves out the outline of one too small
//!   on screen ([`outline_shown`]); a polygon too small at every zoom the tile is drawn at keeps
//!   none. A run on an outlined layer keeps its first copy's edges once ([`RunFrameEdge`]); the
//!   renderer draws them once for each copy, moved by the copy's offset, which places every end
//!   where the copy's own edge has it, since the copies are whole eighths of a pixel apart. Its
//!   copies are not cut to the tile, and the outline of a copy outside it is cut by the pixels
//!   the tile owns, as it is cut by the picture's edge in `rectilis render`.
//!
//! A tessellation or a caught panic that leaves a polygon undrawn puts the polygon's box in the
//! coverage instead (weighted by the share of the box the polygon fills) and counts as `failed`.
//!
//! Memory is charged as it is taken, through the `charge` callback the builder is given: a
//! refusal ends the build with [`Control::Stop`] and a scene marked `over_budget`, which is not
//! to be drawn. The caller releases what [`SceneBuilder::charged`] says when it drops the build.

use std::panic::{self, AssertUnwindSafe};

use lyon_tessellation::path::polygon::Polygon;
use lyon_tessellation::{BuffersBuilder, FillOptions, FillTessellator, FillVertex, VertexBuffers};
use rectilis_geom::{Point, Rect, clip_polygon_to_rect};
use rectilis_index::model::{CellId, Control, LayerKey};
use rectilis_index::query::{
    CellBox, CoverageGrid, Cut, Density, QueryEvent, RepOffsets, RepeatedShape, ShapeBatch, TextHit,
};
use rectilis_index::style::{
    cell_box_coverage, cell_box_outlined, density_coverage, frame_reach, outline_edges,
    outline_shown,
};
use xxhash_rust::xxh3::Xxh3;
use zerocopy::{Immutable, IntoBytes};

use crate::style::FILL_ALPHA;
use crate::tilekey::{TILE_PX, TileKey, tile_rect};

/// Coverage blocks exist for at most this many layer slots in one tile, plus the neutral and
/// depth-cut slots. 66 texture layers stay under wgpu's default `max_texture_array_layers` of 256.
pub const MAX_SCENE_SLOTS: usize = 64;

/// The most texts a scene keeps; the rest are counted in `texts_dropped`.
pub const MAX_SCENE_TEXTS: usize = 256;

/// The longest text kept, in bytes.
pub const MAX_TEXT_BYTES: usize = 128;

/// A polygon whose box is no more than this many pixels on its longest side goes to coverage.
pub const ACCUMULATE_PX: f64 = 2.0;

/// The most instanced runs a scene draws (each is a draw call); the copies of further repeated
/// shapes are drawn one by one.
pub const MAX_SCENE_RUNS: usize = 4096;

/// The most copies a scene draws instanced, over all its runs: the points of a tile's 1/8 pixel
/// lattice. Past it the copies are drawn one by one, and so charged like any polygon, so a tile
/// cannot hand the GPU countless copies for a few bytes.
pub const MAX_SCENE_INSTANCES: u64 = 1 << 22;

/// A repeated shape with fewer copies than this is drawn one copy at a time: a run costs a draw
/// call.
pub const MIN_RUN_INSTANCES: u64 = 4;

/// The positions of instanced copies, in eighths of a pixel, stay within this, so that the GPU
/// adds a copy's offset to a vertex exactly in `f32` (24 bits).
const INSTANCE_LIMIT: i128 = 1 << 22;

/// What tessellating a polygon takes of the heap for each vertex it is given, on top of the
/// polygon the query holds: the clipped copy, the snapped ring, lyon's points, edges and sweep
/// state, and the vertices and indices it adds to the scene (an input vertex becomes about one
/// scene vertex of 16 bytes and three index bytes of triangles). Measured with
///
/// `RECTILIS_COUNT_HEAP=1 cargo test --release --features count-heap -p rectilis-viewer --test scene
/// -- --ignored measure_scene_bytes_per_vertex --nocapture`
///
/// on polygons of 0.4 to 2 million vertices (a snake of staircases on the 1/8 pixel lattice of one
/// tile, which holds no more than about 2.1 million non-collinear points: the 3.2 million of the
/// brief do not fit one tile), as the slope of the live heap's peak.
///
/// Measured on 2026-10-23 (release build): peaks of 75.7, 152.2, 306.7 and 336.3 MB at
/// 0.4, 0.8, 1.6 and 2.0 million vertices. End to end that is 162.8 bytes a vertex, 146.8 less the
/// 16 the query's own `Point`s take and the query accounts for apart. The steepest step, 0.8 to
/// 1.6 million, is 192.5 with the points and 176.5 without them (the scene's buffers grow by
/// doubling and the peak lands on a doubling). The value is that 176.5, the points removed,
/// rounded up to a multiple of 16: 192. The range is 0.4 to 2.0 million vertices, not the
/// brief's 0.4 to 3.2: a tile's 1/8 pixel lattice has 4.2 million points and a simple polygon
/// cannot visit 3.2 million of them without three in a row collinear (which snapping drops).
///
/// It is charged for the vertices that survive clipping and snapping, not for those the query
/// delivered; [`CLIP_BYTES_PER_VERTEX`] covers the copies made on the way.
pub const SCENE_BYTES_PER_VERTEX: u64 = 192;

/// What cutting a polygon to the tile takes for each vertex the query delivered, on top of the
/// polygon itself: the clipped copies of the ring. Measured by `measure_clip_bytes_per_vertex`
/// (same command as above) on polygons of 0.4 to 2 million vertices cut to one tile: peaks of
/// 25.6, 51.2, 102.4 and 128.0 MB, 64 bytes a vertex, 48 less the 16 of the query's own points.
pub const CLIP_BYTES_PER_VERTEX: u64 = 48;

/// The ring and kept points of the snapped polygon, for each vertex that survives the cut.
const SNAP_BYTES_PER_VERTEX: u64 = 2 * size_of::<[i32; 2]>() as u64;

/// Bytes to ask the charge callback for at a time, so a build of many small polygons does not call
/// it for each one. A refusal of a step is retried with the exact amount.
const CHARGE_STEP: u64 = 64 << 10;

/// Pixels along the side of one coverage block.
const BLOCK: usize = 32;
const BLOCK_CELLS: usize = BLOCK * BLOCK;
/// Blocks along the side of a tile.
const BLOCKS_ACROSS: usize = TILE_PX as usize / BLOCK;
/// Blocks along the side of the grid, which has one pixel more than the tile on each side, so one
/// block more on each side: block positions go from -1 to `BLOCKS_ACROSS`.
const BLOCK_GRID: usize = BLOCKS_ACROSS + 2;
/// The index of the neutral buffer among the coverage slots.
const NEUTRAL_IDX: usize = MAX_SCENE_SLOTS;
/// The index of the depth-cut buffer. It is a buffer of its own and not a second colour over the
/// neutral one: two reasons sharing a buffer add their coverage, and the neutral colour at a
/// higher coverage is the colour a denser summary already has (ADR 0003).
const DEPTH_IDX: usize = MAX_SCENE_SLOTS + 1;
const SLOT_COUNT: usize = MAX_SCENE_SLOTS + 2;
/// What a coverage block takes while it is built: its `f32` sums, the bytes it becomes, and its
/// record.
const BLOCK_BYTES: u64 = (BLOCK_CELLS * 4 + BLOCK_CELLS + 32) as u64;
/// Marks a coverage block that has not been made.
const ABSENT: u32 = u32::MAX;

const SNAP: f64 = 8.0;
/// `ACCUMULATE_PX` in 1/8 pixel.
const ACCUMULATE_UNITS: i128 = (ACCUMULATE_PX * SNAP) as i128;
const TILE_UNITS: i128 = TILE_PX as i128 * 8;

/// A vertex of a tile scene: the position in tile pixels, y up; the layer slot that gives the
/// colour; and the alpha it is blended with. `alpha` is [`FILL_ALPHA`] for a polygon, and a
/// summary's strength for an over-cap summary drawn as a rectangle.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, IntoBytes, Immutable)]
pub struct SceneVertex {
    /// Where it is, in tile pixels with y up.
    pub pos: [f32; 2],
    /// The layer slot that gives it its colour.
    pub slot: u32,
    /// The alpha it is blended with.
    pub alpha: f32,
}

/// One edge of a polygon's outline, from `a` to `b` in tile pixels with y up, drawn when its
/// layer's style has an outline ([`SlotTable::with_frames`]) and its polygon is large enough on
/// screen ([`outline_shown`]).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, IntoBytes, Immutable)]
pub struct FrameEdge {
    /// Where it starts.
    pub a: [f32; 2],
    /// Where it ends.
    pub b: [f32; 2],
    /// The layer slot whose outline it is.
    pub slot: u32,
    /// The longer side of the box of the whole polygon, before it was cut to the tile, in tile
    /// pixels.
    pub size: f32,
}

/// One edge of the outline of an instanced run's first copy, from `a` to `b` in tile pixels with
/// y up, drawn once for each copy of run `run`, moved by the copy's offset.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, IntoBytes, Immutable)]
pub struct RunFrameEdge {
    /// Where it starts.
    pub a: [f32; 2],
    /// Where it ends.
    pub b: [f32; 2],
    /// The layer slot whose outline it is.
    pub slot: u32,
    /// The run it belongs to.
    pub run: u32,
}

/// The outline of an instanced run's copies: the edges `TileScene::run_frames[first..][..count]`
/// of its first copy, drawn after the first `at` of the scene's own outline edges, where the
/// copies' outlines would have been among them.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RunFrame {
    /// How many of the scene's own outline edges are drawn before this run's.
    pub at: u32,
    /// Where the run's edges start.
    pub first: u32,
    /// How many edges they are.
    pub count: u32,
    /// The longer side of the box of a copy, in tile pixels.
    pub size: f32,
}

/// A vertex of the first copy of an instanced shape: its position in tile pixels, y up (a whole
/// number of eighths), the layer slot, and the run it belongs to.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, IntoBytes, Immutable)]
pub struct InstanceVertex {
    /// Where it is, in tile pixels with y up.
    pub pos: [f32; 2],
    /// The layer slot that gives it its colour.
    pub slot: u32,
    /// Which run it belongs to.
    pub run: u32,
}

/// Where the copies of a run are, in eighths of a tile pixel from its first copy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunOffsets {
    /// Copy `k` is at `(k / rows) * col + (k % rows) * row`.
    Grid {
        /// How many rows; the columns follow from the run's count.
        rows: u32,
        /// One step along the columns, in eighths of a tile pixel.
        col: [i32; 2],
        /// One step along the rows, in eighths of a tile pixel.
        row: [i32; 2],
    },
    /// Copy `k` is at `TileScene::run_offsets[first + k]`.
    List {
        /// Where the run's offsets start in the scene's list.
        first: u32,
    },
}

/// A repeated shape drawn instanced: the triangles `inst_indices[first_index..][..index_count]`
/// (into `inst_vertices`) drawn `instances` times, after the first `at` indices of the scene's own
/// triangles and before the rest, where its copies would have been.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct InstanceRun {
    /// How many of the scene's own triangles are drawn before this run.
    pub at: u32,
    /// Where the run's triangles start.
    pub first_index: u32,
    /// How many indices they are.
    pub index_count: u32,
    /// How many copies are drawn.
    pub instances: u32,
    /// Where those copies are.
    pub offsets: RunOffsets,
    /// The copies' outline, on an outlined layer.
    pub frame: Option<RunFrame>,
}

/// `v` database units in eighths of a pixel at `level`, when that is a whole number that moves
/// every point by exactly as much as snapping it would (see `Frame::fixed`): any `v` at level 3
/// or finer, a multiple of `2^(level - 3)` above it. `None` otherwise, or past
/// [`INSTANCE_LIMIT`].
fn eighths(level: i32, v: i64) -> Option<i128> {
    let v = i128::from(v);
    let out = if level <= 3 {
        let s = (3 - level) as u32;
        if s >= 64 {
            return (v == 0).then_some(0);
        }
        if v.abs() > INSTANCE_LIMIT >> s.min(126) {
            return None;
        }
        v << s
    } else {
        let s = (level - 3) as u32;
        if s >= 100 {
            return (v == 0).then_some(0);
        }
        let d = 1i128 << s;
        if v % d != 0 {
            return None;
        }
        v / d
    };
    (out.abs() <= INSTANCE_LIMIT).then_some(out)
}

/// Which coverage buffer a block belongs to. The order of the variants is the order the buffers
/// are laid over the picture: what stands for content that was not read goes under the shapes the
/// tile does hold, so those stay readable over it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum BlockSlot {
    /// A placement that was summarised, not opened: the level of detail, a cycle, or a preview
    /// that holds nothing for the cell yet.
    Neutral,
    /// A placement the reader's own depth closed, drawn apart from a summary because a key press
    /// opens it and a zoom will not (ADR 0003).
    DepthCut,
    /// The layer at this slot of the tile's [`SlotTable`].
    Layer(u32),
}

impl BlockSlot {
    /// The word that names this buffer in a coverage block's header on the GPU and in the
    /// scene's digest. The two that carry no layer take sentinels from the top of the range,
    /// which no layer slot reaches: a tile has at most [`MAX_SCENE_SLOTS`] of them.
    /// `coverage.wgsl` reads the same two words back as `NEUTRAL_SLOT` and `DEPTH_SLOT`, which
    /// `the_slot_sentinels_match_the_shaders` holds this to.
    pub fn code(self) -> u32 {
        match self {
            BlockSlot::Neutral => u32::MAX,
            BlockSlot::DepthCut => u32::MAX - 1,
            BlockSlot::Layer(s) => s,
        }
    }
}

/// The coverage of one buffer over a block of 32 x 32 pixels, `cells[y * 32 + x]` with y up
/// from the block's own corner: 0 is nothing and 255 is full coverage. The block is the `bx`th
/// across and the `by`th up, each from 0 to 7 for the tile itself and -1 or 8 for the pixel of
/// margin beyond it, which this tile does not draw.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CoverageBlock {
    /// Which buffer the block belongs to.
    pub slot: BlockSlot,
    /// How far across the tile the block sits.
    pub bx: i8,
    /// How far up the tile it sits.
    pub by: i8,
    /// One value per pixel, with y up from the block's own corner.
    pub cells: Box<[u8; BLOCK_CELLS]>,
}

/// A cell box's outline over a tile: `[left, bottom, right, top]` in tile pixels, and which
/// colour it takes. A depth cut is outlined in `DEPTH_CUT` and every other reason in `NEUTRAL`,
/// so the outline carries the distinction a second time: hue alone is not a channel every reader
/// has (ADR 0003).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SceneOutline {
    /// `[left, bottom, right, top]` in tile pixels.
    pub rect: [f32; 4],
    /// Whether it outlines a placement the reader's own depth closed.
    pub depth_cut: bool,
}

/// What a text on a tile is, which says what colour it takes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TextKind {
    /// A text label, in the colour of its layer slot.
    Label {
        /// The layer slot.
        slot: u32,
    },
    /// The name of a cell drawn as a box at the depth cut, in the depth cut's colour, at the box's
    /// bottom left corner. The window draws it only where the box on screen holds the name as the
    /// font lays it out, so the box's size travels with it.
    CellName {
        /// The box's width and height, in tile pixels.
        room: [f32; 2],
    },
}

/// A text in tile pixels, y up.
#[derive(Clone, Debug, PartialEq)]
pub struct SceneText {
    /// A label or a cell's name.
    pub kind: TextKind,
    /// The text itself.
    pub string: String,
    /// Where it sits, in tile pixels with y up.
    pub pos: [f32; 2],
}

/// How far a cell's name sits inside its box, from the left and bottom edges, in points.
pub const NAME_INSET_PX: f64 = 3.0;

/// The least room a printable ASCII character takes in the labels' 12-point font, in points: the
/// narrowest of them, the space, is 2.75 and no two together are under 5.4 (`tests/fonts.rs`).
/// Any other character is given none.
pub const NAME_MIN_CHAR_PX: f64 = 2.5;

/// The height of the labels' font's line, in points.
pub const NAME_LINE_PX: f64 = 14.0;

/// Whether a box `room` pixels wide and high could hold `name` drawn at `points_px` pixels to the
/// point: false only where it cannot, as each character is given the least room any takes. The
/// scene asks it at one pixel to the point, the least a window draws a label at, so it drops only
/// names that could never fit; the window asks again with its own scale and the box's size on
/// screen before it measures the name with the font itself, which is what decides.
pub fn name_fits(name: &str, room: [f64; 2], points_px: f64) -> bool {
    let chars = name.chars().filter(|c| matches!(c, ' '..='~')).count();
    let wide = (2.0 * NAME_INSET_PX + chars as f64 * NAME_MIN_CHAR_PX) * points_px;
    let high = (2.0 * NAME_INSET_PX + NAME_LINE_PX) * points_px;
    room[0] >= wide && room[1] >= high
}

/// What a scene holds, counted as it is built.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SceneStats {
    /// Polygons drawn, tessellated or not (those added to coverage as tiny ones included).
    pub polygons: u64,
    /// Triangles in the scene: polygons' and rectangles'.
    pub triangles: u64,
    /// Polygons that were rectangles, drawn as two triangles.
    pub rects: u64,
    /// `Density` items, `CellBox`es and layers of `CoverageGrid`s folded in.
    pub summaries: u64,
    /// Summaries (and tiny polygons) of layers past [`MAX_SCENE_SLOTS`], drawn as rectangles.
    pub over_cap_summaries: u64,
    /// Polygons that failed to tessellate or panicked in the tessellator.
    pub failed: u64,
    /// Instanced runs, and the copies they draw (not counted in `polygons`).
    pub runs: u64,
    /// Copies those runs draw.
    pub instances: u64,
    /// What the query returned, by kind, whether or not it left a mark on the tile: the items of
    /// the `CellBoxes`, `Densities` and `Coverage` events the builder was given.
    pub cell_boxes: u64,
    /// Density items it returned.
    pub densities: u64,
    /// Coverage grids it returned.
    pub coverage_grids: u64,
}

/// One tile, ready for the GPU. A pure function of the data source, the generation, the top cell,
/// the depth, the texts flag and the key.
#[derive(Clone, Debug, PartialEq)]
pub struct TileScene {
    /// Which tile this is.
    pub key: TileKey,
    /// The data generation it was built from, so a stale scene can be told.
    pub generation: u64,
    /// The scene's own vertices.
    pub vertices: Vec<SceneVertex>,
    /// Triangles of `vertices`, three indices each, in the order they are drawn.
    pub indices: Vec<u32>,
    /// Neutral blocks first, then by slot, row and column.
    pub coverage: Vec<CoverageBlock>,
    /// Outlines `[x0, y0, x1, y1]` of single copies of cells several pixels across, in tile
    /// pixels, centred on pixel rows and columns.
    pub outlines: Vec<SceneOutline>,
    /// The edges of the polygons of outlined layers, in the order the polygons came.
    pub frames: Vec<FrameEdge>,
    /// The labels to draw.
    pub texts: Vec<SceneText>,
    /// Labels left out because the tile had too many.
    pub texts_dropped: u64,
    /// The first copies of the instanced shapes, their triangles, the runs that draw them, and
    /// the offsets of runs that list them.
    pub inst_vertices: Vec<InstanceVertex>,
    /// Triangles over those vertices.
    pub inst_indices: Vec<u32>,
    /// The runs that draw them.
    pub runs: Vec<InstanceRun>,
    /// The offsets a listed run uses, in eighths of a tile pixel.
    pub run_offsets: Vec<[i32; 2]>,
    /// The outline edges of the first copies of runs on outlined layers.
    pub run_frames: Vec<RunFrameEdge>,
    /// Every cell the build read, with its version; see `SkeletonSnapshot::unchanged`. `None`
    /// means always rebuild.
    pub deps: Option<Vec<(CellId, u32)>>,
    /// What building the scene found and drew.
    pub stats: SceneStats,
    /// A charge was refused: the scene is empty and is not to be drawn. Build it again later.
    pub over_budget: bool,
}

impl TileScene {
    /// The heap the scene holds: every buffer by its length. A scene may be bigger than one
    /// frame's upload allowance and still be a scene.
    pub fn bytes(&self) -> u64 {
        let texts: usize = self
            .texts
            .iter()
            .map(|t| size_of::<SceneText>() + t.string.len())
            .sum();
        (self.vertices.len() * size_of::<SceneVertex>()
            + self.indices.len() * size_of::<u32>()
            + self.coverage.len() * (size_of::<CoverageBlock>() + BLOCK_CELLS)
            + self.outlines.len() * size_of::<SceneOutline>()
            + self.frames.len() * size_of::<FrameEdge>()
            + texts
            + self.inst_vertices.len() * size_of::<InstanceVertex>()
            + self.inst_indices.len() * size_of::<u32>()
            + self.runs.len() * size_of::<InstanceRun>()
            + self.run_offsets.len() * size_of::<[i32; 2]>()
            + self.run_frames.len() * size_of::<RunFrameEdge>()
            + self
                .deps
                .as_ref()
                .map_or(0, |d| d.len() * size_of::<(CellId, u32)>())) as u64
    }
}

/// A hash of everything a scene holds, for the determinism tests.
pub fn scene_digest(s: &TileScene) -> u64 {
    let mut h = Xxh3::new();
    h.update(&[s.key.level as u8]);
    h.update(&s.key.ix.to_le_bytes());
    h.update(&s.key.iy.to_le_bytes());
    h.update(&s.generation.to_le_bytes());
    h.update(&[u8::from(s.over_budget)]);
    h.update(&(s.vertices.len() as u64).to_le_bytes());
    h.update(s.vertices.as_slice().as_bytes());
    h.update(&(s.indices.len() as u64).to_le_bytes());
    h.update(s.indices.as_slice().as_bytes());
    h.update(&(s.coverage.len() as u64).to_le_bytes());
    for b in &s.coverage {
        h.update(&b.slot.code().to_le_bytes());
        h.update(&[b.bx as u8, b.by as u8]);
        h.update(&b.cells[..]);
    }
    h.update(&(s.outlines.len() as u64).to_le_bytes());
    for o in &s.outlines {
        h.update(o.rect.as_bytes());
        h.update(&[u8::from(o.depth_cut)]);
    }
    // A scene with no outlined polygon hashes as it did before outlines existed.
    if !s.frames.is_empty() {
        h.update(&(s.frames.len() as u64).to_le_bytes());
        h.update(s.frames.as_slice().as_bytes());
    }
    h.update(&(s.texts.len() as u64).to_le_bytes());
    for t in &s.texts {
        // A label hashes as it did before cell names; no slot is `u32::MAX`.
        match t.kind {
            TextKind::Label { slot } => h.update(&slot.to_le_bytes()),
            TextKind::CellName { room } => {
                h.update(&u32::MAX.to_le_bytes());
                h.update(room.as_bytes());
            }
        }
        h.update(&(t.string.len() as u64).to_le_bytes());
        h.update(t.string.as_bytes());
        h.update(t.pos.as_bytes());
    }
    h.update(&s.texts_dropped.to_le_bytes());
    match &s.deps {
        None => h.update(&[0]),
        Some(d) => {
            h.update(&[1]);
            h.update(&(d.len() as u64).to_le_bytes());
            for (c, v) in d {
                h.update(&c.0.to_le_bytes());
                h.update(&v.to_le_bytes());
            }
        }
    }
    let st = &s.stats;
    for v in [
        st.polygons,
        st.triangles,
        st.rects,
        st.summaries,
        st.over_cap_summaries,
        st.failed,
    ] {
        h.update(&v.to_le_bytes());
    }
    // A scene with nothing instanced hashes as it did before runs existed.
    if !(s.runs.is_empty() && s.inst_vertices.is_empty() && s.inst_indices.is_empty()) {
        h.update(&(s.inst_vertices.len() as u64).to_le_bytes());
        h.update(s.inst_vertices.as_slice().as_bytes());
        h.update(&(s.inst_indices.len() as u64).to_le_bytes());
        h.update(s.inst_indices.as_slice().as_bytes());
        h.update(&(s.runs.len() as u64).to_le_bytes());
        for r in &s.runs {
            hash_run(&mut h, r);
        }
        h.update(&(s.run_offsets.len() as u64).to_le_bytes());
        h.update(s.run_offsets.as_slice().as_bytes());
        h.update(&st.runs.to_le_bytes());
        h.update(&st.instances.to_le_bytes());
    }
    // A scene with no outlined run hashes as it did before runs were outlined.
    if !s.run_frames.is_empty() {
        h.update(&(s.run_frames.len() as u64).to_le_bytes());
        h.update(s.run_frames.as_slice().as_bytes());
    }
    h.digest()
}

/// Feeds a run to a hash, field by field.
pub fn hash_run(h: &mut Xxh3, r: &InstanceRun) {
    for v in [r.at, r.first_index, r.index_count, r.instances] {
        h.update(&v.to_le_bytes());
    }
    match r.offsets {
        RunOffsets::Grid { rows, col, row } => {
            h.update(&[0]);
            h.update(&rows.to_le_bytes());
            h.update(col.as_bytes());
            h.update(row.as_bytes());
        }
        RunOffsets::List { first } => {
            h.update(&[1]);
            h.update(&first.to_le_bytes());
        }
    }
    // A run with no outline hashes as it did before runs were outlined.
    if let Some(f) = r.frame {
        for v in [f.at, f.first, f.count, f.size.to_bits()] {
            h.update(&v.to_le_bytes());
        }
    }
}

/// The slot of every layer, which is its position in the index's layer list. A tile gives coverage
/// blocks to the first [`MAX_SCENE_SLOTS`] distinct layers it sees; the rest are drawn as
/// rectangles.
#[derive(Clone, Debug, Default)]
pub struct SlotTable {
    /// Sorted by key, for lookup.
    sorted: Vec<(LayerKey, u32)>,
    count: usize,
    /// The outline width of each slot whose polygons get their edges recorded, 0 for none;
    /// empty for no outline at all.
    framed: Vec<u32>,
}

impl SlotTable {
    /// `keys` in layer-list order. A key listed twice keeps its first position.
    pub fn new(keys: Vec<LayerKey>) -> SlotTable {
        let count = keys.len();
        let mut sorted: Vec<(LayerKey, u32)> = keys
            .into_iter()
            .enumerate()
            .map(|(i, k)| (k, i as u32))
            .collect();
        sorted.sort();
        sorted.dedup_by_key(|(k, _)| *k);
        SlotTable {
            sorted,
            count,
            framed: Vec::new(),
        }
    }

    /// The same table, with the edges of the polygons of each slot `widths` gives an outline
    /// width (by its position in the list; 0 for none) recorded for an outline. Recording costs
    /// scene memory, so a layer without an outline records none.
    pub fn with_frames(mut self, widths: Vec<u32>) -> SlotTable {
        self.framed = widths;
        self
    }

    /// Whether `slot`'s polygons are outlined.
    pub fn framed(&self, slot: u32) -> bool {
        self.framed.get(slot as usize).is_some_and(|&w| w > 0)
    }

    /// How many tile pixels past its tile a scene takes in, so that the widest outline of a
    /// polygon outside the tile, or cut at its border, still lands whole on the tile's pixels; one
    /// with no outline, the pixel a fill's edge needs. An outline's width and its reach
    /// ([`frame_reach`]) are in pixels of the screen, and a tile pixel is more than half a screen
    /// pixel and at most one (a level's pixels are the largest no larger than the camera's), so
    /// the reach is twice [`frame_reach`] in tile pixels: enough at every zoom the scene is drawn
    /// at, since one scene serves them all.
    pub fn reach(&self) -> u32 {
        self.framed
            .iter()
            .filter(|&&w| w > 0)
            .map(|&w| 2 * frame_reach(w))
            .max()
            .unwrap_or(1)
    }

    /// The slot of `key`; a layer the table does not list is slot 0, as `rectilis render` does.
    pub fn slot(&self, key: LayerKey) -> u32 {
        self.sorted
            .binary_search_by_key(&key, |&(k, _)| k)
            .map_or(0, |i| self.sorted[i].1)
    }

    /// Layers listed.
    pub fn len(&self) -> usize {
        self.count
    }

    /// Whether none are.
    pub fn is_empty(&self) -> bool {
        self.count == 0
    }
}

/// Where the tile is: pixel arithmetic in `i128` from the tile's index, so a tile far from the
/// origin, or finer than a database unit, loses nothing.
#[derive(Clone, Copy)]
struct Frame {
    level: i32,
    ix: i64,
    iy: i64,
    /// The tile grown by [`SlotTable::reach`] pixels, in database units (rounded outwards).
    clip: Rect,
    /// Those pixels.
    reach: i128,
}

/// `k * 2^level` rounded down and up, saturating well inside `i128`.
fn scale(k: i128, level: i32) -> (i128, i128) {
    if level >= 0 {
        let bits = 128 - k.unsigned_abs().leading_zeros() as i32;
        let v = if k == 0 {
            0
        } else if bits + level > 120 {
            i128::MAX / 2 * k.signum()
        } else {
            k << level
        };
        (v, v)
    } else {
        let s = -level;
        (k >> s, -((-k) >> s))
    }
}

fn clamp_i64(v: i128) -> i64 {
    v.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64
}

impl Frame {
    fn new(key: TileKey, reach: u32) -> Option<Frame> {
        // A level outside the range, or a tile wholly outside `i64`, holds nothing.
        tile_rect(key)?;
        let level = i32::from(key.level);
        let reach = i128::from(reach);
        let axis = |i: i64| {
            let o = i128::from(i) * i128::from(TILE_PX);
            (
                clamp_i64(scale(o - reach, level).0),
                clamp_i64(scale(o + i128::from(TILE_PX) + reach, level).1),
            )
        };
        let (x0, x1) = axis(key.ix);
        let (y0, y1) = axis(key.iy);
        Some(Frame {
            level,
            ix: key.ix,
            iy: key.iy,
            clip: Rect {
                min: Point::new(x0, y0),
                max: Point::new(x1, y1),
            },
            reach,
        })
    }

    /// `v` database units in `index`'s axis, in tile pixels times `2^frac`, rounded to nearest.
    fn fixed(&self, v: i64, index: i64, frac: u32) -> i128 {
        let v = i128::from(v);
        let in_tile = if self.level <= 0 {
            v << (frac + (-self.level) as u32)
        } else {
            ((v << frac) + (1i128 << (self.level - 1))) >> self.level
        };
        in_tile - (i128::from(index) << (8 + frac))
    }

    /// Tile pixels, as exact as an `f64` holds.
    fn px(&self, v: i64, index: i64) -> f64 {
        self.fixed(v, index, 16) as f64 / 65536.0
    }

    fn x(&self, v: i64) -> f64 {
        self.px(v, self.ix)
    }

    fn y(&self, v: i64) -> f64 {
        self.px(v, self.iy)
    }

    /// The box in tile pixels as `(left, bottom, right, top)`.
    fn pixels_of(&self, r: &Rect) -> (f64, f64, f64, f64) {
        (
            self.x(r.min.x),
            self.y(r.min.y),
            self.x(r.max.x),
            self.y(r.max.y),
        )
    }
}

/// How the cells of a grid along one axis fall on pixels: for each cell the pixels it overlaps and
/// by how much of each (in pixels, up to one). The pixels include the one of margin on each side
/// of the tile (-1 and `limit`).
struct Strips {
    /// Where cell `i`'s pixels start in `pixels`; `n + 1` entries.
    start: Vec<usize>,
    pixels: Vec<(i32, f32)>,
}

impl Strips {
    /// From the `n + 1` ascending edges of the cells in pixels, for an axis of `limit` pixels.
    fn new(edges: &[f64], limit: f64) -> Strips {
        let mut start = vec![0];
        let mut pixels = Vec::new();
        for w in edges.windows(2) {
            let (lo, hi) = (w[0].min(w[1]), w[0].max(w[1]));
            if lo.is_finite() && hi.is_finite() && hi > -1.0 && lo < limit + 1.0 && hi > lo {
                let first = lo.max(-1.0).floor() as i32;
                let last = (hi.min(limit + 1.0).ceil() as i32).min(limit as i32 + 1);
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

    fn of(&self, i: usize) -> &[(i32, f32)] {
        &self.pixels[self.start[i]..self.start[i + 1]]
    }
}

/// The pixels the cells of a `side` x `side` grid over `bbox` fall on.
struct Plan {
    bbox: Rect,
    side: u32,
    xs: Vec<f64>,
    ys: Vec<f64>,
    cols: Strips,
    rows: Strips,
}

/// The coverage sums of the blocks touched so far.
struct Accum {
    /// For each slot and block position, where the block is in `blocks`; empty until the first.
    index: Vec<u32>,
    blocks: Vec<AccBlock>,
}

struct AccBlock {
    /// Which buffer the block belongs to.
    slot: BlockSlot,
    bx: i8,
    by: i8,
    sums: Box<[f32; BLOCK_CELLS]>,
}

#[cfg(test)]
#[derive(Clone, Copy, PartialEq, Eq)]
enum Fault {
    Error,
    Panic,
}

/// Builds the scene of one tile from its query events.
pub struct SceneBuilder<'a> {
    key: TileKey,
    generation: u64,
    frame: Option<Frame>,
    slots: &'a SlotTable,
    charge: &'a dyn Fn(u64) -> bool,
    /// What has been charged: a high-water mark of what the build holds.
    charged: u64,
    over: bool,
    buffers: VertexBuffers<SceneVertex, u32>,
    acc: Accum,
    outlines: Vec<SceneOutline>,
    frames: Vec<FrameEdge>,
    texts: Vec<SceneText>,
    text_bytes: u64,
    texts_dropped: u64,
    deps: Option<Vec<(CellId, u32)>>,
    /// Names the cells of depth-cut boxes, when the builder was given a source of names.
    names: Option<&'a dyn Fn(CellId) -> Option<String>>,
    stats: SceneStats,
    /// Scratch for the polygon being drawn, kept between polygons.
    ring: Vec<[i32; 2]>,
    kept: Vec<[i32; 2]>,
    path: Vec<lyon_tessellation::math::Point>,
    tess: Option<FillTessellator>,
    plan: Option<Plan>,
    /// The layer slots that have a coverage buffer in this tile: the first `MAX_SCENE_SLOTS`
    /// distinct ones to ask for one, in the order they arrived. Position is the buffer's index.
    assigned: Vec<u32>,
    last_assigned: Option<(u32, usize)>,
    /// The first copies of instanced shapes, their runs and listed offsets.
    inst: VertexBuffers<InstanceVertex, u32>,
    runs: Vec<InstanceRun>,
    run_offsets: Vec<[i32; 2]>,
    run_frames: Vec<RunFrameEdge>,
    instances: u64,
    #[cfg(test)]
    fault: Option<Fault>,
}

impl<'a> SceneBuilder<'a> {
    /// A builder for `key`. `charge(bytes)` asks for memory and says whether it is granted.
    pub fn new(
        key: TileKey,
        generation: u64,
        slots: &'a SlotTable,
        charge: &'a dyn Fn(u64) -> bool,
    ) -> SceneBuilder<'a> {
        SceneBuilder {
            key,
            generation,
            frame: Frame::new(key, slots.reach()),
            slots,
            charge,
            charged: 0,
            over: false,
            buffers: VertexBuffers::new(),
            acc: Accum {
                index: Vec::new(),
                blocks: Vec::new(),
            },
            outlines: Vec::new(),
            frames: Vec::new(),
            texts: Vec::new(),
            text_bytes: 0,
            texts_dropped: 0,
            deps: None,
            names: None,
            stats: SceneStats::default(),
            ring: Vec::new(),
            kept: Vec::new(),
            path: Vec::new(),
            tess: None,
            plan: None,
            assigned: Vec::new(),
            last_assigned: None,
            inst: VertexBuffers::new(),
            runs: Vec::new(),
            run_offsets: Vec::new(),
            run_frames: Vec::new(),
            instances: 0,
            #[cfg(test)]
            fault: None,
        }
    }

    /// Where the names of cells come from: a cell drawn as a box at the depth cut whose box could
    /// hold its name ([`name_fits`]) gets it as a [`TextKind::CellName`] text, counted against
    /// [`MAX_SCENE_TEXTS`] like any label. Without one, depth-cut boxes are drawn unnamed.
    pub fn set_names(&mut self, names: &'a dyn Fn(CellId) -> Option<String>) {
        self.names = Some(names);
    }

    /// The cells the build read; kept with the scene.
    pub fn set_deps(&mut self, deps: Option<Vec<(CellId, u32)>>) {
        self.deps = deps;
    }

    /// Bytes charged so far; the caller releases them when it drops the build.
    pub fn charged(&self) -> u64 {
        self.charged
    }

    /// Whether a charge was refused.
    pub fn over_budget(&self) -> bool {
        self.over
    }

    /// What the build holds now, by capacity.
    fn held(&self) -> u64 {
        (self.buffers.vertices.capacity() * size_of::<SceneVertex>()
            + self.buffers.indices.capacity() * size_of::<u32>()
            + self.acc.index.capacity() * size_of::<u32>()
            + self.acc.blocks.len() * BLOCK_BYTES as usize
            + self.outlines.capacity() * size_of::<SceneOutline>()
            + self.frames.capacity() * size_of::<FrameEdge>()
            + self.inst.vertices.capacity() * size_of::<InstanceVertex>()
            + self.inst.indices.capacity() * size_of::<u32>()
            + self.runs.capacity() * size_of::<InstanceRun>()
            + self.run_offsets.capacity() * size_of::<[i32; 2]>()
            + self.run_frames.capacity() * size_of::<RunFrameEdge>()
            + self
                .deps
                .as_ref()
                .map_or(0, |d| d.len() * size_of::<(CellId, u32)>())) as u64
            + self.text_bytes
    }

    /// Makes sure `need` bytes are charged, asking for a step at a time; `false`, with the build
    /// marked over budget, when the charge is refused.
    fn ensure(&mut self, need: u64) -> bool {
        if need <= self.charged {
            return true;
        }
        let want = need - self.charged;
        let step = want.max(CHARGE_STEP);
        if (self.charge)(step) {
            self.charged += step;
            return true;
        }
        if step > want && (self.charge)(want) {
            self.charged += want;
            return true;
        }
        self.over = true;
        false
    }

    /// Room for `verts` more vertices and `idx` more indices, charged before it is allocated.
    fn room(&mut self, verts: usize, idx: usize) -> bool {
        let b = &self.buffers;
        let (vl, vc, il, ic) = (
            b.vertices.len(),
            b.vertices.capacity(),
            b.indices.len(),
            b.indices.capacity(),
        );
        if vl + verts > u32::MAX as usize {
            self.over = true;
            return false;
        }
        let vn = (vl + verts > vc).then(|| (vc * 2).max(vl + verts).max(64));
        let inn = (il + idx > ic).then(|| (ic * 2).max(il + idx).max(96));
        if vn.is_none() && inn.is_none() {
            return true;
        }
        let extra = vn.map_or(0, |n| (n - vc) * size_of::<SceneVertex>())
            + inn.map_or(0, |n| (n - ic) * size_of::<u32>());
        if !self.ensure(self.held() + extra as u64) {
            return false;
        }
        if let Some(n) = vn {
            self.buffers.vertices.reserve_exact(n - vl);
        }
        if let Some(n) = inn {
            self.buffers.indices.reserve_exact(n - il);
        }
        true
    }

    /// Feeds the builder one event. Returns `Stop` once a charge was refused.
    pub fn event(&mut self, e: &QueryEvent) -> Control {
        if self.over {
            return Control::Stop;
        }
        let Some(frame) = self.frame else {
            return Control::Continue;
        };
        match e {
            QueryEvent::CellBoxes(v) => self.stats.cell_boxes += v.len() as u64,
            QueryEvent::Densities(v) => self.stats.densities += v.len() as u64,
            QueryEvent::Coverage(v) => self.stats.coverage_grids += v.len() as u64,
            _ => {}
        }
        match e {
            QueryEvent::Shapes(b) => self.shapes(&frame, b),
            QueryEvent::Texts(t) => self.texts(&frame, t),
            QueryEvent::CellBoxes(v) => {
                for b in v {
                    if self.over {
                        break;
                    }
                    self.cell_box(&frame, b);
                }
            }
            QueryEvent::Densities(v) => {
                let mut last: Option<(LayerKey, u32)> = None;
                for d in v {
                    if self.over {
                        break;
                    }
                    let slot = match last {
                        Some((k, s)) if k == d.key => s,
                        _ => {
                            let s = self.slots.slot(d.key);
                            last = Some((d.key, s));
                            s
                        }
                    };
                    self.density(&frame, d, slot);
                }
            }
            QueryEvent::Coverage(v) => {
                for g in v {
                    if self.over {
                        break;
                    }
                    self.grid(&frame, g);
                }
            }
            // The viewer draws to a pixel; half a database unit of rounding is below what a
            // screen can show, and a viewer makes no measurement that would turn on it.
            QueryEvent::Instances(_) | QueryEvent::Rounded(_) => {}
            QueryEvent::Repeated(r) => self.repeated(&frame, r),
        }
        if self.over {
            Control::Stop
        } else {
            Control::Continue
        }
    }

    /// Finishes the scene. After a refused charge it is empty and flagged `over_budget`.
    pub fn finish(mut self) -> TileScene {
        if !self.over {
            let held = self.held();
            self.ensure(held);
        }
        // The empty blocks are counted, and paid for, before one of them is made.
        let ghosts = if self.over {
            Vec::new()
        } else {
            self.ghost_keys()
        };
        if !self.over && !ghosts.is_empty() {
            let held = self.held();
            self.ensure(
                held + ghosts.len() as u64 * (BLOCK_CELLS + size_of::<CoverageBlock>()) as u64,
            );
        }
        if self.over {
            return TileScene {
                key: self.key,
                generation: self.generation,
                vertices: Vec::new(),
                indices: Vec::new(),
                coverage: Vec::new(),
                outlines: Vec::new(),
                frames: Vec::new(),
                texts: Vec::new(),
                texts_dropped: self.texts_dropped,
                inst_vertices: Vec::new(),
                inst_indices: Vec::new(),
                runs: Vec::new(),
                run_offsets: Vec::new(),
                run_frames: Vec::new(),
                deps: None,
                stats: self.stats,
                over_budget: true,
            };
        }
        let mut coverage = self.coverage_blocks(&ghosts);
        coverage.sort_unstable_by_key(|b| (b.slot, b.by, b.bx));
        let mut vertices = self.buffers.vertices;
        let mut indices = self.buffers.indices;
        if vertices.capacity() > vertices.len() + vertices.len() / 8 {
            vertices.shrink_to_fit();
        }
        if indices.capacity() > indices.len() + indices.len() / 8 {
            indices.shrink_to_fit();
        }
        TileScene {
            key: self.key,
            generation: self.generation,
            vertices,
            indices,
            coverage,
            outlines: self.outlines,
            frames: self.frames,
            texts: self.texts,
            texts_dropped: self.texts_dropped,
            inst_vertices: self.inst.vertices,
            inst_indices: self.inst.indices,
            runs: self.runs,
            run_offsets: self.run_offsets,
            run_frames: self.run_frames,
            deps: self.deps,
            stats: self.stats,
            over_budget: false,
        }
    }

    // ----- coverage -------------------------------------------------------------------------

    /// A pixel's coverage as the byte it is stored as.
    fn stored(sum: f32) -> u8 {
        (sum.clamp(0.0, 1.0) * 255.0).round() as u8
    }

    /// The empty blocks (of the tile or its margin) that border a block with content at an edge,
    /// as `(layer, bx, by)`, in the order the content blocks were made: the renderer reads a
    /// pixel's neighbours across a block boundary, a pixel of an absent block can be reached by a
    /// footprint that spills in from the next, and the blocks of the margin are drawn too, so that
    /// a pixel on the tile's edge is covered at every multisample and not only at those inside
    /// the tile. This makes no block, only a list of positions, so that what they will take can
    /// be charged first.
    fn ghost_keys(&self) -> Vec<(BlockSlot, i8, i8)> {
        let content = |b: &AccBlock| b.sums.iter().any(|&s| Self::stored(s) != 0);
        let mut present: std::collections::HashSet<(BlockSlot, i8, i8)> = self
            .acc
            .blocks
            .iter()
            .filter(|b| content(b))
            .map(|b| (b.slot, b.bx, b.by))
            .collect();
        let grid = -1..BLOCKS_ACROSS as i8 + 1;
        let mut ghosts = Vec::new();
        for b in self.acc.blocks.iter().filter(|b| content(b)) {
            for dy in -1i8..=1 {
                for dx in -1i8..=1 {
                    let (gx, gy) = (b.bx + dx, b.by + dy);
                    if (dx == 0 && dy == 0)
                        || !grid.contains(&gx)
                        || !grid.contains(&gy)
                        || present.contains(&(b.slot, gx, gy))
                    {
                        continue;
                    }
                    // The ghost is at `(dx, dy)` from this block, so it reads this block's cells
                    // along the side that faces it.
                    let xs = match dx {
                        -1 => 0..1,
                        1 => BLOCK - 1..BLOCK,
                        _ => 0..BLOCK,
                    };
                    let ys = match dy {
                        -1 => 0..1,
                        1 => BLOCK - 1..BLOCK,
                        _ => 0..BLOCK,
                    };
                    let touches = ys
                        .clone()
                        .any(|y| xs.clone().any(|x| Self::stored(b.sums[y * BLOCK + x]) != 0));
                    if touches {
                        present.insert((b.slot, gx, gy));
                        ghosts.push((b.slot, gx, gy));
                    }
                }
            }
        }
        ghosts
    }

    /// The blocks that have content, as bytes, and the empty ones at `ghosts`. Not sorted.
    fn coverage_blocks(&self, ghosts: &[(BlockSlot, i8, i8)]) -> Vec<CoverageBlock> {
        let mut out: Vec<CoverageBlock> = Vec::with_capacity(self.acc.blocks.len() + ghosts.len());
        for b in &self.acc.blocks {
            let mut cells = Box::new([0u8; BLOCK_CELLS]);
            let mut any = false;
            for (c, &s) in cells.iter_mut().zip(b.sums.iter()) {
                *c = Self::stored(s);
                any |= *c != 0;
            }
            if any {
                out.push(CoverageBlock {
                    slot: b.slot,
                    bx: b.bx,
                    by: b.by,
                    cells,
                });
            }
        }
        out.extend(ghosts.iter().map(|&(slot, bx, by)| CoverageBlock {
            slot,
            bx,
            by,
            cells: Box::new([0u8; BLOCK_CELLS]),
        }));
        out
    }

    /// The block of `slot_idx` at `(bx, by)` (each from -1 to 8), made if it is not there; `None`
    /// when it would not be paid for.
    fn block_at(&mut self, slot_idx: usize, bx: i32, by: i32) -> Option<usize> {
        let slot = match slot_idx {
            NEUTRAL_IDX => BlockSlot::Neutral,
            DEPTH_IDX => BlockSlot::DepthCut,
            i => BlockSlot::Layer(self.assigned.get(i).copied().unwrap_or(0)),
        };
        if self.acc.index.is_empty() {
            let need = self.held() + (SLOT_COUNT * BLOCK_GRID * BLOCK_GRID * 4) as u64;
            if !self.ensure(need) {
                return None;
            }
            self.acc.index = vec![ABSENT; SLOT_COUNT * BLOCK_GRID * BLOCK_GRID];
        }
        let cell = (slot_idx * BLOCK_GRID + (by + 1) as usize) * BLOCK_GRID + (bx + 1) as usize;
        let at = self.acc.index[cell];
        if at != ABSENT {
            return Some(at as usize);
        }
        if !self.ensure(self.held() + BLOCK_BYTES) {
            return None;
        }
        let at = self.acc.blocks.len();
        self.acc.index[cell] = at as u32;
        self.acc.blocks.push(AccBlock {
            slot,
            bx: bx as i8,
            by: by as i8,
            sums: Box::new([0.0; BLOCK_CELLS]),
        });
        Some(at)
    }

    /// Adds `weight` times the share of each pixel the box covers to the buffer of `slot_idx`.
    /// The box is `(left, bottom, right, top)` in tile pixels; what falls within a pixel of the
    /// tile is kept.
    fn add(&mut self, slot_idx: usize, (l, b, r, t): (f64, f64, f64, f64), weight: f32) {
        let side = f64::from(TILE_PX);
        if self.over
            || !(l.is_finite() && b.is_finite() && r.is_finite() && t.is_finite())
            || r <= -1.0
            || t <= -1.0
            || l >= side + 1.0
            || b >= side + 1.0
            || r <= l
            || t <= b
            || weight <= 0.0
        {
            return;
        }
        let top = TILE_PX as i32 + 1;
        let (x0, y0) = (l.max(-1.0).floor() as i32, b.max(-1.0).floor() as i32);
        let (x1, y1) = (
            (r.min(side + 1.0).ceil() as i32).min(top),
            (t.min(side + 1.0).ceil() as i32).min(top),
        );
        let block = BLOCK as i32;
        for by in y0.div_euclid(block)..=(y1 - 1).div_euclid(block) {
            for bx in x0.div_euclid(block)..=(x1 - 1).div_euclid(block) {
                let Some(at) = self.block_at(slot_idx, bx, by) else {
                    return;
                };
                let sums = &mut self.acc.blocks[at].sums;
                for py in (by * block).max(y0)..((by + 1) * block).min(y1) {
                    let oy = (t.min(f64::from(py) + 1.0) - b.max(f64::from(py))).max(0.0);
                    for px in (bx * block).max(x0)..((bx + 1) * block).min(x1) {
                        let ox = (r.min(f64::from(px) + 1.0) - l.max(f64::from(px))).max(0.0);
                        sums[((py - by * block) * block + (px - bx * block)) as usize] +=
                            (ox * oy) as f32 * weight;
                    }
                }
            }
        }
    }

    /// The coverage buffer of layer `slot` in this tile: the first `MAX_SCENE_SLOTS` distinct
    /// layers to ask get one, in arrival order, which is a function of the events alone.
    fn coverage_idx(&mut self, slot: u32) -> Option<usize> {
        if let Some((s, i)) = self.last_assigned
            && s == slot
        {
            return Some(i);
        }
        let at = match self.assigned.iter().position(|&s| s == slot) {
            Some(i) => i,
            None if self.assigned.len() < MAX_SCENE_SLOTS => {
                self.assigned.push(slot);
                self.assigned.len() - 1
            }
            None => return None,
        };
        self.last_assigned = Some((slot, at));
        Some(at)
    }

    /// A summary of strength `cover` (1 is full) for `slot`: coverage for the first
    /// [`MAX_SCENE_SLOTS`] layers a tile sees, a rectangle for the rest.
    fn summary(&mut self, slot: u32, boxed: (f64, f64, f64, f64), cover: f32) {
        let (l, b, r, t) = boxed;
        let side = f64::from(TILE_PX);
        // A box that leaves nothing in the tile or its pixel of margin does not take one of its
        // slots.
        if !(r > -1.0
            && t > -1.0
            && l < side + 1.0
            && b < side + 1.0
            && r > l
            && t > b
            && cover > 0.0)
        {
            return;
        }
        if let Some(idx) = self.coverage_idx(slot) {
            self.add(idx, boxed, cover);
        } else {
            self.stats.over_cap_summaries += 1;
            self.quad(boxed, slot, FILL_ALPHA * cover.clamp(0.0, 1.0));
        }
    }

    /// Two triangles over a box of tile pixels cut to the tile, at `alpha`.
    fn quad(&mut self, (l, b, r, t): (f64, f64, f64, f64), slot: u32, alpha: f32) {
        let side = f64::from(TILE_PX);
        let (l, r) = (l.clamp(0.0, side), r.clamp(0.0, side));
        let (b, t) = (b.clamp(0.0, side), t.clamp(0.0, side));
        if !(r > l && t > b) || !self.room(4, 6) {
            return;
        }
        let (l, b, r, t) = (l as f32, b as f32, r as f32, t as f32);
        self.push_quad([l, b, r, t], slot, alpha);
    }

    fn push_quad(&mut self, [l, b, r, t]: [f32; 4], slot: u32, alpha: f32) {
        let first = self.buffers.vertices.len() as u32;
        let v = |x, y| SceneVertex {
            pos: [x, y],
            slot,
            alpha,
        };
        self.buffers
            .vertices
            .extend([v(l, b), v(r, b), v(r, t), v(l, t)]);
        self.buffers
            .indices
            .extend([first, first + 1, first + 2, first, first + 2, first + 3]);
        self.stats.triangles += 2;
    }

    // ----- summaries ------------------------------------------------------------------------

    fn density(&mut self, f: &Frame, d: &Density, slot: u32) {
        let cover = density_coverage(d);
        self.stats.summaries += 1;
        self.summary(slot, f.pixels_of(&d.bbox), cover);
    }

    fn cell_box(&mut self, f: &Frame, b: &CellBox) {
        // Placements that take no area (cells with no geometry) leave nothing to show.
        let Some(cover) = cell_box_coverage(b) else {
            return;
        };
        // A depth cut goes in its own buffer and its own colour, flat; the rest are summaries
        // shaded by coverage (ADR 0003). The buffer is chosen by the reason, not by the colour:
        // two colours that happened to be equal would otherwise collapse the two buffers into one.
        let depth_cut = b.cut == Cut::Depth;
        let idx = if depth_cut { DEPTH_IDX } else { NEUTRAL_IDX };
        let at = f.pixels_of(&b.bbox);
        self.stats.summaries += 1;
        self.add(idx, at, cover);
        let (l, bt, r, t) = at;
        let side = f64::from(TILE_PX);
        if cell_box_outlined(b, r - l, t - bt)
            && r > 0.0
            && t > 0.0
            && l < side
            && bt < side
            && self.ensure(self.held() + size_of::<SceneOutline>() as u64)
        {
            // Edges outside the tile are kept near it: nothing there is drawn.
            let c = |v: f64| v.clamp(-4.0, side + 4.0) as f32;
            self.outlines.push(SceneOutline {
                rect: [
                    c(l.floor() + 0.5),
                    c(bt.floor() + 0.5),
                    c(r.ceil() - 0.5),
                    c(t.ceil() - 0.5),
                ],
                depth_cut,
            });
        }
        if depth_cut {
            self.cell_name(b.cell, at);
        }
    }

    /// The name of the cell of a depth-cut box at `at` (tile pixels), when the box could hold it,
    /// in the one tile that holds the box's bottom left corner, inset. The name is looked up only
    /// for a box that could hold a line.
    fn cell_name(&mut self, cell: CellId, at: (f64, f64, f64, f64)) {
        let Some(names) = self.names else { return };
        let (l, bt, r, t) = at;
        let room = [r - l, t - bt];
        let pos = [l + NAME_INSET_PX, bt + NAME_INSET_PX];
        let side = f64::from(TILE_PX);
        if !name_fits("", room, 1.0)
            || !(0.0..side).contains(&pos[0])
            || !(0.0..side).contains(&pos[1])
        {
            return;
        }
        let Some(name) = names(cell) else { return };
        let mut end = name.len().min(MAX_TEXT_BYTES);
        while !name.is_char_boundary(end) {
            end -= 1;
        }
        let name = &name[..end];
        if !name_fits(name, room, 1.0) {
            return;
        }
        if self.texts.len() >= MAX_SCENE_TEXTS {
            self.texts_dropped += 1;
            return;
        }
        let bytes = (size_of::<SceneText>() + name.len()) as u64;
        if !self.ensure(self.held() + bytes) {
            return;
        }
        self.text_bytes += bytes;
        self.texts.push(SceneText {
            kind: TextKind::CellName {
                room: room.map(|v| v.min(f64::from(f32::MAX)) as f32),
            },
            string: name.to_string(),
            pos: pos.map(|v| v as f32),
        });
    }

    fn grid(&mut self, f: &Frame, g: &CoverageGrid) {
        let n = g.side as usize;
        if n == 0 {
            return;
        }
        for (k, layer) in g.layers.iter().enumerate() {
            if layer.cells.len() < n * n {
                continue;
            }
            // How the cells fall on pixels is worked out for the first layer of a grid, and
            // again only when the next grid is somewhere else.
            if !matches!(&self.plan, Some(p) if p.bbox == g.bbox && p.side == g.side) {
                let edge = |lo: i64, hi: i64, i: usize| {
                    clamp_i64(
                        i128::from(lo) + (i128::from(hi) - i128::from(lo)) * i as i128 / n as i128,
                    )
                };
                let xs: Vec<f64> = (0..=n)
                    .map(|i| f.x(edge(g.bbox.min.x, g.bbox.max.x, i)))
                    .collect();
                let ys: Vec<f64> = (0..=n)
                    .map(|i| f.y(edge(g.bbox.min.y, g.bbox.max.y, i)))
                    .collect();
                let side = f64::from(TILE_PX);
                self.plan = Some(Plan {
                    bbox: g.bbox,
                    side: g.side,
                    cols: Strips::new(&xs, side),
                    rows: Strips::new(&ys, side),
                    xs,
                    ys,
                });
            }
            let Some(plan) = self.plan.take() else {
                return;
            };
            self.stats.summaries += 1;
            // A grid that misses the tile takes no slot, and nor does a layer of it with no covered
            // cell on the tile's pixels (its margin included): a grid is not cut to the query's
            // region, so its box can meet the tile while a layer's coverage lies only outside it.
            let on_tile = |ox: usize, oy: usize| {
                g.value(k, ox, oy) != 0
                    && !plan.cols.of(ox).is_empty()
                    && !plan.rows.of(oy).is_empty()
            };
            if plan.cols.pixels.is_empty()
                || plan.rows.pixels.is_empty()
                || !(0..n).any(|oy| (0..n).any(|ox| on_tile(ox, oy)))
            {
                self.plan = Some(plan);
                continue;
            }
            match layer.key {
                None => {
                    self.fold_layer(&plan, g, k, NEUTRAL_IDX);
                }
                Some(key) => {
                    let slot = self.slots.slot(key);
                    if let Some(idx) = self.coverage_idx(slot) {
                        self.fold_layer(&plan, g, k, idx);
                    } else {
                        self.stats.over_cap_summaries += 1;
                        self.rect_layer(&plan, g, k, slot);
                    }
                }
            }
            self.plan = Some(plan);
            if self.over {
                return;
            }
        }
    }

    /// Adds layer `k` of `g` to the buffer of `slot_idx`, its cells placed as `plan` says.
    fn fold_layer(&mut self, plan: &Plan, g: &CoverageGrid, k: usize, slot_idx: usize) {
        let n = g.side as usize;
        let top = f32::from(g.layers[k].top.max(1));
        let mut here: Option<((i32, i32), usize)> = None;
        let block = BLOCK as i32;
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
                        let at = (px.div_euclid(block), py.div_euclid(block));
                        let index = match here {
                            Some((key, index)) if key == at => index,
                            _ => {
                                let Some(index) = self.block_at(slot_idx, at.0, at.1) else {
                                    return;
                                };
                                here = Some((at, index));
                                index
                            }
                        };
                        self.acc.blocks[index].sums
                            [(py.rem_euclid(block) * block + px.rem_euclid(block)) as usize] +=
                            sx * sy * weight;
                    }
                }
            }
        }
    }

    /// Draws layer `k` of `g` for a slot past the cap: each cell with a value is a rectangle at
    /// that fraction of the fill strength.
    fn rect_layer(&mut self, plan: &Plan, g: &CoverageGrid, k: usize, slot: u32) {
        let n = g.side as usize;
        let top = f32::from(g.layers[k].top.max(1));
        for oy in 0..n {
            for ox in 0..n {
                let v = g.value(k, ox, oy);
                if v == 0 {
                    continue;
                }
                let boxed = (plan.xs[ox], plan.ys[oy], plan.xs[ox + 1], plan.ys[oy + 1]);
                self.quad(boxed, slot, FILL_ALPHA * (f32::from(v) / top).min(1.0));
                if self.over {
                    return;
                }
            }
        }
    }

    // ----- texts ----------------------------------------------------------------------------

    fn texts(&mut self, f: &Frame, hits: &[TextHit]) {
        let side = f64::from(TILE_PX);
        for h in hits {
            let (x, y) = (f.x(h.at.x), f.y(h.at.y));
            if !(0.0..=side).contains(&x) || !(0.0..=side).contains(&y) {
                continue;
            }
            if self.texts.len() >= MAX_SCENE_TEXTS {
                self.texts_dropped += 1;
                continue;
            }
            let mut end = h.string.len().min(MAX_TEXT_BYTES);
            while !h.string.is_char_boundary(end) {
                end -= 1;
            }
            let bytes = (size_of::<SceneText>() + end) as u64;
            if !self.ensure(self.held() + bytes) {
                return;
            }
            self.text_bytes += bytes;
            self.texts.push(SceneText {
                kind: TextKind::Label {
                    slot: self.slots.slot(h.key),
                },
                string: h.string[..end].to_string(),
                pos: [x as f32, y as f32],
            });
        }
    }

    // ----- polygons -------------------------------------------------------------------------

    fn shapes(&mut self, f: &Frame, b: &ShapeBatch) {
        let slot = self.slots.slot(b.key);
        for pair in b.starts.windows(2) {
            if self.over {
                return;
            }
            let Some(points) = b.points.get(pair[0] as usize..pair[1] as usize) else {
                continue;
            };
            if points.len() >= 3 {
                self.polygon(f, slot, points);
            }
        }
    }

    // ----- repeated shapes -------------------------------------------------------------------

    /// A repeated shape: one instanced run when that draws exactly what its copies would, else
    /// its copies one by one, in order, as the expanded query would have sent them.
    fn repeated(&mut self, f: &Frame, r: &RepeatedShape) {
        if r.points.len() < 3 {
            return;
        }
        let slot = self.slots.slot(r.key);
        if self.instanced(f, slot, r) {
            return;
        }
        // The copy being drawn is held next to the shape's own points.
        let copy = (r.points.len() * size_of::<Point>()) as u64;
        if !self.ensure(self.held() + copy) {
            return;
        }
        r.for_each_copy(|points| {
            if !self.over {
                self.polygon(f, slot, points);
            }
        });
    }

    /// Draws `r` as one run if it can be drawn exactly that way (see the module doc) and returns
    /// `true`; `false`, with nothing changed, when its copies must be drawn one by one. A refused
    /// charge ends the build and also returns `true`.
    fn instanced(&mut self, f: &Frame, slot: u32, r: &RepeatedShape) -> bool {
        let n = r.copies();
        if n < MIN_RUN_INSTANCES
            || n > u64::from(u32::MAX)
            || self.runs.len() >= MAX_SCENE_RUNS
            || self.instances.saturating_add(n) > MAX_SCENE_INSTANCES
        {
            return false;
        }
        let m = r.points.len();
        let manhattan = (0..m).all(|i| {
            let (a, b) = (r.points[i], r.points[(i + 1) % m]);
            a.x == b.x || a.y == b.y
        });
        if !manhattan {
            return false;
        }
        // The copies are placed from the first one, whose own position is snapped like any
        // polygon's; each other is a whole number of eighths away from it. A grid's first copy is
        // the one at the start of both its ranges, worked out here rather than taken from
        // `offsets()`, which leaves out an offset past `i64`.
        let first = match &r.offsets {
            RepOffsets::Grid {
                cols,
                rows,
                col_step,
                row_step,
                origin,
            } => {
                let (i, j) = (i128::from(cols.start), i128::from(rows.start));
                let at = |o: i64, c: i64, w: i64| {
                    i64::try_from(i128::from(o) + i * i128::from(c) + j * i128::from(w)).ok()
                };
                match (
                    at(origin.x, col_step.x, row_step.x),
                    at(origin.y, col_step.y, row_step.y),
                ) {
                    (Some(x), Some(y)) => Point::new(x, y),
                    _ => return false,
                }
            }
            RepOffsets::List(v) => match v.first() {
                Some(&p) => p,
                None => return false,
            },
        };
        let level = f.level;
        let rel = |o: Point| -> Option<[i128; 2]> {
            Some([
                eighths(level, o.x.checked_sub(first.x)?)?,
                eighths(level, o.y.checked_sub(first.y)?)?,
            ])
        };
        // How far the copies reach from the first, in eighths, along each axis.
        let (grid, reach) = match &r.offsets {
            RepOffsets::Grid {
                cols,
                rows,
                col_step,
                row_step,
                ..
            } => {
                let (nc, nr) = (
                    i128::from(cols.end - cols.start),
                    i128::from(rows.end - rows.start),
                );
                let (Some(cx), Some(cy), Some(rx), Some(ry)) = (
                    eighths(level, col_step.x),
                    eighths(level, col_step.y),
                    eighths(level, row_step.x),
                    eighths(level, row_step.y),
                ) else {
                    return false;
                };
                let reach = (
                    (nc - 1) * cx.abs() + (nr - 1) * rx.abs(),
                    (nc - 1) * cy.abs() + (nr - 1) * ry.abs(),
                );
                let Ok(rows) = u32::try_from(nr) else {
                    return false;
                };
                (
                    Some((rows, [cx as i32, cy as i32], [rx as i32, ry as i32])),
                    reach,
                )
            }
            RepOffsets::List(v) => {
                let mut reach = (0i128, 0i128);
                for &o in v {
                    let Some([x, y]) = rel(o) else {
                        return false;
                    };
                    reach = (reach.0.max(x.abs()), reach.1.max(y.abs()));
                }
                (None, reach)
            }
        };
        // The first copy, in database units and then in eighths of a pixel.
        let mut at = Vec::with_capacity(m);
        for p in &r.points {
            let (Some(x), Some(y)) = (p.x.checked_add(first.x), p.y.checked_add(first.y)) else {
                return false;
            };
            at.push(Point::new(x, y));
        }
        let (mut x_lo, mut x_hi, mut y_lo, mut y_hi) = (i64::MAX, i64::MIN, i64::MAX, i64::MIN);
        for p in &at {
            x_lo = x_lo.min(p.x);
            x_hi = x_hi.max(p.x);
            y_lo = y_lo.min(p.y);
            y_hi = y_hi.max(p.y);
        }
        let (mut x0, mut x1, mut y0, mut y1) = (i128::MAX, i128::MIN, i128::MAX, i128::MIN);
        for p in &at {
            let (x, y) = (f.fixed(p.x, f.ix, 3), f.fixed(p.y, f.iy, 3));
            x0 = x0.min(x);
            x1 = x1.max(x);
            y0 = y0.min(y);
            y1 = y1.max(y);
        }
        let tiny = x1 - x0 <= ACCUMULATE_UNITS && y1 - y0 <= ACCUMULATE_UNITS;
        let wide = x1 - x0 > TILE_UNITS || y1 - y0 > TILE_UNITS;
        let far = [x0, x1, y0, y1]
            .into_iter()
            .map(i128::abs)
            .max()
            .unwrap_or(0);
        if tiny
            || wide
            || reach.0 > INSTANCE_LIMIT
            || reach.1 > INSTANCE_LIMIT
            || far + reach.0.max(reach.1) > INSTANCE_LIMIT
        {
            return false;
        }
        let need = self.held() + (m * size_of::<Point>()) as u64 * 2;
        if !self.ensure(need) {
            return true;
        }
        self.snap(f, &at);
        if self.kept.len() < 3 {
            // Nothing of any copy would be drawn.
            return true;
        }
        let run = self.runs.len() as u32;
        let (v0, i0) = (self.inst.vertices.len(), self.inst.indices.len());
        if let Some([l, b, rt, t]) = rectangle_of(&self.kept) {
            if !self.inst_room(4, 6) {
                return true;
            }
            let e = |v: i32| v as f32 / SNAP as f32;
            let v = |x: i32, y: i32| InstanceVertex {
                pos: [e(x), e(y)],
                slot,
                run,
            };
            let first = v0 as u32;
            self.inst
                .vertices
                .extend([v(l, b), v(rt, b), v(rt, t), v(l, t)]);
            self.inst
                .indices
                .extend([first, first + 1, first + 2, first, first + 2, first + 3]);
        } else {
            match self.tessellate_run(slot, run) {
                Some(true) => {}
                Some(false) => return true,
                None => {
                    self.inst.vertices.truncate(v0);
                    self.inst.indices.truncate(i0);
                    return false;
                }
            }
        }
        // The offsets, charged before they are made.
        let offsets = match grid {
            Some((rows, col, row)) => RunOffsets::Grid { rows, col, row },
            None => {
                if !self.ensure(self.held() + n * size_of::<[i32; 2]>() as u64) {
                    return true;
                }
                let first_offset = self.run_offsets.len() as u32;
                self.run_offsets.reserve_exact(n as usize);
                for o in r.offsets() {
                    // Checked above, one by one.
                    let [x, y] = rel(o).unwrap_or([0, 0]);
                    self.run_offsets.push([x as i32, y as i32]);
                }
                RunOffsets::List {
                    first: first_offset,
                }
            }
        };
        if self.runs.len() == self.runs.capacity() {
            let more = self.runs.capacity().max(16);
            if !self.ensure(self.held() + (more * size_of::<InstanceRun>()) as u64) {
                return true;
            }
            self.runs.reserve_exact(more);
        }
        // The first copy's outline, drawn once for each copy; none for a copy too small at every
        // zoom the tile is drawn at, since a tile pixel is at most a pixel of the screen.
        let size = (f.x(x_hi) - f.x(x_lo)).max(f.y(y_hi) - f.y(y_lo));
        let frame = if self.slots.framed(slot) && outline_shown(size) {
            let Some((first, count)) = self.run_frame_edges(f, slot, run, &at) else {
                return true;
            };
            Some(RunFrame {
                at: self.frames.len() as u32,
                first,
                count,
                size: size as f32,
            })
        } else {
            None
        };
        self.runs.push(InstanceRun {
            at: self.buffers.indices.len() as u32,
            first_index: i0 as u32,
            index_count: (self.inst.indices.len() - i0) as u32,
            instances: n as u32,
            offsets,
            frame,
        });
        self.instances += n;
        self.stats.runs += 1;
        self.stats.instances += n;
        self.stats.triangles += ((self.inst.indices.len() - i0) / 3) as u64;
        true
    }

    /// Records the edges of `at`, the first copy of run `run`, for the outline of every copy, in
    /// tile pixels as exact as an `f32` holds (as [`SceneBuilder::frame_edges`] records a
    /// polygon's). The copy is not cut, so every edge is its own. `Some((first, count))` for where
    /// they are in the run edges, `None` when the memory for them is refused.
    fn run_frame_edges(
        &mut self,
        f: &Frame,
        slot: u32,
        run: u32,
        at: &[Point],
    ) -> Option<(u32, u32)> {
        let m = at.len();
        let (len, cap) = (self.run_frames.len(), self.run_frames.capacity());
        if len + m > cap {
            let grown = (cap * 2).max(len + m).max(64);
            let extra = (grown - cap) * size_of::<RunFrameEdge>();
            if !self.ensure(self.held() + extra as u64) {
                return None;
            }
            self.run_frames.reserve_exact(grown - len);
        }
        let px = |p: Point| [f.x(p.x) as f32, f.y(p.y) as f32];
        for i in 0..m {
            let (a, b) = (px(at[i]), px(at[(i + 1) % m]));
            if a != b {
                self.run_frames.push(RunFrameEdge { a, b, slot, run });
            }
        }
        Some((len as u32, (self.run_frames.len() - len) as u32))
    }

    /// Room for `verts` more vertices and `idx` more indices of instanced shapes, charged before
    /// it is allocated.
    fn inst_room(&mut self, verts: usize, idx: usize) -> bool {
        let b = &self.inst;
        let (vl, vc, il, ic) = (
            b.vertices.len(),
            b.vertices.capacity(),
            b.indices.len(),
            b.indices.capacity(),
        );
        if vl + verts > u32::MAX as usize || il + idx > u32::MAX as usize {
            self.over = true;
            return false;
        }
        let vn = (vl + verts > vc).then(|| (vc * 2).max(vl + verts).max(64));
        let inn = (il + idx > ic).then(|| (ic * 2).max(il + idx).max(96));
        if vn.is_none() && inn.is_none() {
            return true;
        }
        let extra = vn.map_or(0, |n| (n - vc) * size_of::<InstanceVertex>())
            + inn.map_or(0, |n| (n - ic) * size_of::<u32>());
        if !self.ensure(self.held() + extra as u64) {
            return false;
        }
        if let Some(n) = vn {
            self.inst.vertices.reserve_exact(n - vl);
        }
        if let Some(n) = inn {
            self.inst.indices.reserve_exact(n - il);
        }
        true
    }

    /// Tessellates `self.kept` into the instanced buffers for run `run`: `Some(true)` when done,
    /// `Some(false)` when a charge was refused, `None` when the tessellator failed or put a vertex
    /// off the eighth-pixel lattice (the copies are then drawn one by one; the caller drops what
    /// was added).
    fn tessellate_run(&mut self, slot: u32, run: u32) -> Option<bool> {
        let n = self.kept.len();
        if !self.inst_room(n, 3 * n) {
            return Some(false);
        }
        if !self.ensure(self.held() + n as u64 * SCENE_BYTES_PER_VERTEX) {
            return Some(false);
        }
        self.path.clear();
        self.path.extend(
            self.kept
                .iter()
                .map(|&[x, y]| lyon_tessellation::math::point(x as f32 / 8.0, y as f32 / 8.0)),
        );
        let v0 = self.inst.vertices.len();
        let mut tess = self.tess.take().unwrap_or_default();
        let done = panic::catch_unwind(AssertUnwindSafe(|| {
            let mut out = BuffersBuilder::new(&mut self.inst, |v: FillVertex| InstanceVertex {
                pos: v.position().to_array(),
                slot,
                run,
            });
            tess.tessellate_polygon(
                Polygon {
                    points: &self.path,
                    closed: true,
                },
                &FillOptions::even_odd().with_tolerance(0.125),
                &mut out,
            )
            .map_err(|_| ())
        }));
        match done {
            Ok(r) => {
                self.tess = Some(tess);
                r.ok()?;
            }
            Err(_) => return None,
        }
        let on_lattice = self.inst.vertices[v0..].iter().all(|v| {
            v.pos.iter().all(|&c| {
                (c * 8.0).fract() == 0.0 && f64::from(c * 8.0).abs() <= INSTANCE_LIMIT as f64
            })
        });
        on_lattice.then_some(true)
    }

    fn polygon(&mut self, f: &Frame, slot: u32, points: &[Point]) {
        // The box in database units, then in 1/8 pixels.
        let (mut min, mut max) = (points[0], points[0]);
        for p in &points[1..] {
            min = Point::new(min.x.min(p.x), min.y.min(p.y));
            max = Point::new(max.x.max(p.x), max.y.max(p.y));
        }
        let fx = |v: i64| f.fixed(v, f.ix, 3);
        let fy = |v: i64| f.fixed(v, f.iy, 3);
        let (x0, x1, y0, y1) = (fx(min.x), fx(max.x), fy(min.y), fy(max.y));
        // Past the grown tile, in eighths: one pixel, or as far as the widest outline reaches.
        let m = 8 * f.reach;
        if x1 < -m || y1 < -m || x0 > TILE_UNITS + m || y0 > TILE_UNITS + m {
            return;
        }
        if x1 - x0 <= ACCUMULATE_UNITS && y1 - y0 <= ACCUMULATE_UNITS {
            let (bw, bh) = ((x1 - x0) as i64, (y1 - y0) as i64);
            let mut twice = 0i64;
            let mut prev: Option<(i64, i64)> = None;
            let first = (fx(points[0].x) - x0, fy(points[0].y) - y0);
            for p in points {
                let at = ((fx(p.x) - x0) as i64, (fy(p.y) - y0) as i64);
                if let Some(q) = prev {
                    twice += q.0 * at.1 - at.0 * q.1;
                }
                prev = Some(at);
            }
            if let Some(q) = prev {
                twice += q.0 * first.1 as i64 - first.0 as i64 * q.1;
            }
            if twice != 0 && bw > 0 && bh > 0 {
                let weight = (twice.abs() as f64 / (2.0 * (bw * bh) as f64)).min(1.0) as f32;
                self.stats.polygons += 1;
                let boxed = (
                    x0 as f64 / SNAP,
                    y0 as f64 / SNAP,
                    x1 as f64 / SNAP,
                    y1 as f64 / SNAP,
                );
                self.summary(slot, boxed, weight);
                return;
            }
        }
        // Outside the grown tile: nothing of it is drawn.
        let c = &f.clip;
        if max.x < c.min.x || min.x > c.max.x || max.y < c.min.y || min.y > c.max.y {
            return;
        }
        let inside = min.x >= c.min.x && max.x <= c.max.x && min.y >= c.min.y && max.y <= c.max.y;
        // Cutting the polygon copies it, for every vertex the query delivered; what is left after
        // the cut is charged below, and lyon's share only for what survives snapping.
        if !inside {
            let need = self.held() + points.len() as u64 * CLIP_BYTES_PER_VERTEX;
            if !self.ensure(need) {
                return;
            }
        }
        let clipped;
        let cut: &[Point] = if inside {
            points
        } else {
            let Some(p) = clip_polygon_to_rect(points, c) else {
                return;
            };
            clipped = p;
            &clipped
        };
        let need = self.held() + cut.len() as u64 * SNAP_BYTES_PER_VERTEX;
        if !self.ensure(need) {
            return;
        }
        // The outline of a polygon too small at every zoom the tile is drawn at is never drawn,
        // since a tile pixel is at most a pixel of the screen; its edges are not kept.
        let size = (f.x(max.x) - f.x(min.x)).max(f.y(max.y) - f.y(min.y));
        if self.slots.framed(slot) && outline_shown(size) && !self.frame_edges(f, slot, cut, size) {
            return;
        }
        self.snap(f, cut);
        if self.kept.len() < 3 {
            return;
        }
        self.stats.polygons += 1;
        if let Some([l, b, r, t]) = rectangle_of(&self.kept) {
            if self.room(4, 6) {
                let e = |v: i32| v as f32 / SNAP as f32;
                self.push_quad([e(l), e(b), e(r), e(t)], slot, FILL_ALPHA);
                self.stats.rects += 1;
            }
            return;
        }
        self.tessellate(slot);
    }

    /// Records the edges of `cut` (the polygon cut to the grown tile) for an outline, in tile
    /// pixels as exact as an `f32` holds: the outline shader places each end on an eighth of a
    /// target pixel, by the core's rule, as `rectilis render` places it on an eighth of a picture
    /// pixel. An edge the cut made is not one of the polygon's and is left out, by the rule
    /// `rectilis render` leaves out the edges its own cut makes ([`outline_edges`]). `false` when
    /// the memory for them is refused. `size` is the longer side of the box of the polygon before
    /// it was cut, in tile pixels, by which the renderer leaves out an outline too small on
    /// screen.
    fn frame_edges(&mut self, f: &Frame, slot: u32, cut: &[Point], size: f64) -> bool {
        let need = self.held() + (cut.len() * size_of::<FrameEdge>()) as u64;
        if self.frames.len() + cut.len() > self.frames.capacity() {
            let grown = (self.frames.capacity() * 2).max(self.frames.len() + cut.len());
            let extra = (grown - self.frames.capacity()) * size_of::<FrameEdge>();
            if !self.ensure(self.held().max(need) + extra as u64) {
                return false;
            }
            self.frames.reserve_exact(grown - self.frames.len());
        }
        let at = |p: Point| [f.x(p.x) as f32, f.y(p.y) as f32];
        for (p, q) in outline_edges(cut, &f.clip) {
            let (a, b) = (at(p), at(q));
            if a != b {
                self.frames.push(FrameEdge {
                    a,
                    b,
                    slot,
                    size: size as f32,
                });
            }
        }
        true
    }

    /// Fills `self.kept` with `cut` snapped to 1/8 pixel, repeated points and points that
    /// continue straight on dropped.
    fn snap(&mut self, f: &Frame, cut: &[Point]) {
        const LIMIT: i128 = 1 << 30;
        self.ring.clear();
        for p in cut {
            let q = [
                f.fixed(p.x, f.ix, 3).clamp(-LIMIT, LIMIT) as i32,
                f.fixed(p.y, f.iy, 3).clamp(-LIMIT, LIMIT) as i32,
            ];
            if self.ring.last() != Some(&q) {
                self.ring.push(q);
            }
        }
        if self.ring.len() > 1 && self.ring.first() == self.ring.last() {
            self.ring.pop();
        }
        self.kept.clear();
        let n = self.ring.len();
        if n < 3 {
            return;
        }
        for i in 0..n {
            let (a, b, c) = (
                self.ring[(i + n - 1) % n],
                self.ring[i],
                self.ring[(i + 1) % n],
            );
            if !straight(a, b, c) {
                self.kept.push(b);
            }
        }
    }

    /// Tessellates `self.kept` into the scene, even-odd. A failure or a panic leaves the scene as
    /// it was, puts the polygon's box in coverage and counts in `failed`.
    fn tessellate(&mut self, slot: u32) {
        // The scene's buffers grow by about one vertex and three indices for each point kept.
        // Room is made, and charged, before lyon pushes into them; the rest of what the polygon
        // takes while it is tessellated is charged at `SCENE_BYTES_PER_VERTEX` a kept point.
        let n = self.kept.len();
        if !self.room(n, 3 * n) {
            return;
        }
        let need = self.held() + n as u64 * SCENE_BYTES_PER_VERTEX;
        if !self.ensure(need) {
            return;
        }
        self.path.clear();
        self.path.extend(
            self.kept
                .iter()
                .map(|&[x, y]| lyon_tessellation::math::point(x as f32 / 8.0, y as f32 / 8.0)),
        );
        let (v0, i0) = (self.buffers.vertices.len(), self.buffers.indices.len());
        let mut tess = self.tess.take().unwrap_or_default();
        #[cfg(test)]
        let fault = self.fault;
        let done = panic::catch_unwind(AssertUnwindSafe(|| {
            #[cfg(test)]
            match fault {
                Some(Fault::Panic) => panic!("injected tessellator panic"),
                Some(Fault::Error) => return Err(()),
                None => {}
            }
            let mut out = BuffersBuilder::new(&mut self.buffers, |v: FillVertex| SceneVertex {
                pos: v.position().to_array(),
                slot,
                alpha: FILL_ALPHA,
            });
            tess.tessellate_polygon(
                Polygon {
                    points: &self.path,
                    closed: true,
                },
                &FillOptions::even_odd().with_tolerance(0.125),
                &mut out,
            )
            .map_err(|_| ())
        }));
        match done {
            Ok(Ok(())) => {
                self.tess = Some(tess);
                self.stats.triangles += ((self.buffers.indices.len() - i0) / 3) as u64;
            }
            other => {
                // A panic may leave the tessellator inconsistent: it is not kept.
                if other.is_ok() {
                    self.tess = Some(tess);
                }
                self.buffers.vertices.truncate(v0);
                self.buffers.indices.truncate(i0);
                self.stats.failed += 1;
                self.fall_back(slot);
            }
        }
    }

    /// The polygon in `self.kept` as coverage: its box, weighted by the share of it the polygon
    /// fills (all of it when that is nothing).
    fn fall_back(&mut self, slot: u32) {
        let k = &self.kept;
        let (mut x0, mut x1, mut y0, mut y1) = (i64::MAX, i64::MIN, i64::MAX, i64::MIN);
        let mut twice = 0i128;
        for (i, &[x, y]) in k.iter().enumerate() {
            let [nx, ny] = k[(i + 1) % k.len()];
            let (x, y, nx, ny) = (i64::from(x), i64::from(y), i64::from(nx), i64::from(ny));
            x0 = x0.min(x);
            x1 = x1.max(x);
            y0 = y0.min(y);
            y1 = y1.max(y);
            twice += i128::from(x) * i128::from(ny) - i128::from(nx) * i128::from(y);
        }
        let box_area = (x1 - x0) as f64 * (y1 - y0) as f64;
        let weight = if box_area > 0.0 && twice != 0 {
            (twice.unsigned_abs() as f64 / 2.0 / box_area).min(1.0) as f32
        } else {
            1.0
        };
        let boxed = (
            x0 as f64 / SNAP,
            y0 as f64 / SNAP,
            x1 as f64 / SNAP,
            y1 as f64 / SNAP,
        );
        self.summary(slot, boxed, weight);
    }
}

/// Whether `b` continues straight on from `a` to `c`.
fn straight(a: [i32; 2], b: [i32; 2], c: [i32; 2]) -> bool {
    let (d1, d2) = (
        (
            i64::from(b[0]) - i64::from(a[0]),
            i64::from(b[1]) - i64::from(a[1]),
        ),
        (
            i64::from(c[0]) - i64::from(b[0]),
            i64::from(c[1]) - i64::from(b[1]),
        ),
    );
    d1.0 * d2.1 - d1.1 * d2.0 == 0 && d1.0 * d2.0 + d1.1 * d2.1 > 0
}

/// `[left, bottom, right, top]` of a ring that is a simple rectangle: exactly four corners, every
/// edge axis-parallel and the area the box's. A path that goes back on itself keeps its turning
/// points, so it is not one (even-odd would leave part of it empty).
fn rectangle_of(ring: &[[i32; 2]]) -> Option<[i32; 4]> {
    if ring.len() != 4 {
        return None;
    }
    let mut twice = 0i64;
    let (mut x0, mut x1, mut y0, mut y1) = (i32::MAX, i32::MIN, i32::MAX, i32::MIN);
    for i in 0..4 {
        let (p, q) = (ring[i], ring[(i + 1) % 4]);
        if p[0] != q[0] && p[1] != q[1] {
            return None;
        }
        twice += i64::from(p[0]) * i64::from(q[1]) - i64::from(q[0]) * i64::from(p[1]);
        x0 = x0.min(p[0]);
        x1 = x1.max(p[0]);
        y0 = y0.min(p[1]);
        y1 = y1.max(p[1]);
    }
    let area = (i64::from(x1) - i64::from(x0)) * (i64::from(y1) - i64::from(y0));
    (area > 0 && twice.abs() == 2 * area).then_some([x0, y0, x1, y1])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key() -> TileKey {
        TileKey {
            level: 0,
            ix: 0,
            iy: 0,
        }
    }

    fn lshape() -> QueryEvent {
        let pts = [(0, 0), (100, 0), (100, 50), (50, 50), (50, 100), (0, 100)];
        QueryEvent::Shapes(ShapeBatch {
            key: LayerKey {
                layer: 0,
                datatype: 0,
            },
            starts: vec![0, 6],
            points: pts.iter().map(|&(x, y)| Point::new(x, y)).collect(),
        })
    }

    fn run(fault: Option<Fault>) -> TileScene {
        let slots = SlotTable::new(vec![LayerKey {
            layer: 0,
            datatype: 0,
        }]);
        let mut b = SceneBuilder::new(key(), 1, &slots, &|_| true);
        b.fault = fault;
        assert_eq!(b.event(&lshape()), Control::Continue);
        b.finish()
    }

    #[test]
    fn a_tessellation_error_or_panic_becomes_coverage_and_counts() {
        let good = run(None);
        assert_eq!(good.stats.failed, 0);
        assert!(!good.vertices.is_empty());
        for fault in [Fault::Error, Fault::Panic] {
            let s = run(Some(fault));
            assert_eq!(s.stats.failed, 1);
            assert!(s.vertices.is_empty() && s.indices.is_empty());
            assert_eq!(s.stats.triangles, 0);
            // The L fills three quarters of its box: 191 of 255.
            let b = s
                .coverage
                .iter()
                .find(|b| b.bx == 0 && b.by == 0)
                .expect("the box is in coverage");
            assert_eq!(b.cells[10 * BLOCK + 10], 191);
        }
    }

    #[test]
    fn the_empty_blocks_are_listed_before_any_is_made() {
        let layer = LayerKey {
            layer: 0,
            datatype: 0,
        };
        let slots = SlotTable::new(vec![layer]);
        let density = QueryEvent::Densities(vec![Density {
            key: layer,
            bbox: Rect {
                min: Point::new(0, 0),
                max: Point::new(64, 64),
            },
            count: 9,
            area: 2048,
        }]);
        let build = |cap: u64| {
            let granted = std::cell::Cell::new(0u64);
            let charge = |n: u64| {
                if granted.get() + n <= cap {
                    granted.set(granted.get() + n);
                    true
                } else {
                    false
                }
            };
            let mut b = SceneBuilder::new(key(), 1, &slots, &charge);
            b.event(&density);
            // Four blocks hold the box; the ring around them is 12 empty ones, none made yet.
            assert_eq!(b.ghost_keys().len(), 12);
            (b.finish(), granted.get())
        };
        let (whole, charged) = build(u64::MAX);
        // The charge covers the content blocks, the index and the 12 empty ones.
        assert!(charged >= (16 * BLOCK_CELLS) as u64);
        assert!(!whole.over_budget);
        assert_eq!(whole.coverage.len(), 16);
    }

    #[test]
    fn scale_saturates_instead_of_overflowing() {
        assert_eq!(scale(0, 56), (0, 0));
        assert_eq!(scale(5, 2), (20, 20));
        assert_eq!(scale(-5, -1), (-3, -2));
        let (lo, hi) = scale(1 << 71, 56);
        assert_eq!(lo, hi);
        assert!(lo > i128::from(i64::MAX));
        assert_eq!(clamp_i64(scale(-(1 << 71), 56).0), i64::MIN);
    }
}
