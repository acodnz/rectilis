// SPDX-License-Identifier: MIT OR Apache-2.0
//! Shape tiles: a loose quadtree over a cell's geometry and the stream a tile is stored as.
//!
//! A raw tile is a run of groups in ascending `(layer, datatype, kind)` order; each group is
//! `layer, datatype, kind, count` as varints (kind 0 shapes, 1 texts) followed by `count`
//! records. Origins are zigzag deltas from the previous record's origin in the group, taken with
//! wrapping arithmetic so any pair of `i64` coordinates round-trips. A shape record is a tag (bit
//! 0 polygon, bit 1 has a repetition, bit 2 Manhattan point list, only with bit 0), then either the
//! rectangle's min corner, width and height or the polygon's vertex count, first vertex and
//! successive vertex deltas, then the repetition. A Manhattan polygon stores each later vertex as
//! one varint `magnitude << 2 | direction` (0 +x, 1 +y, 2 -x, 3 -y); its steps are never zero, and
//! its closing edge is axis-parallel too. Consecutive steps may share an axis, as the collinear
//! vertices of a fragmented polygon do. Tag bit 3 says the shape has properties, and the
//! record ends with its `PropertyRef` as a varint.
//! A text record is `string_id << 2 | has_properties << 1 | has_repetition`, the position
//! delta, the repetition and then the `PropertyRef` when it has one.
//! A repetition is a kind byte (0 grid, 1 explicit) and its body.
use std::collections::BTreeMap;
use std::ops::Range;

use rectilis_geom::{Point, Rect};

use crate::blocks::{DEFAULT_DECODE_BYTES, MAX_BLOCK_RAW, compress, inflate_within};
use crate::coverage::{self, Accumulator};
use crate::error::IndexError;
pub use crate::model::Control;
use crate::model::{Geometry, LayerKey, PropertyRef, Rep, Shape, TextItem, rep_bbox};
use crate::varint::{ByteReader, put_svarint, put_uvarint, uvarint_len};

/// The largest tile side exponent honoured (coordinates span at most 2^64); anything above is
/// treated as this, which also keeps every product below `i128::MAX`.
const MAX_LOG2_SIDE: u32 = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// Which tile of a cell's quadtree: a level and a position in it.
pub struct TileKey {
    /// Which level, the root being 0.
    pub level: u8,
    /// The tile's column at that level.
    pub tx: u32,
    /// The tile's row at that level.
    pub ty: u32,
}

fn side(log2_side: u8, level: u32) -> i128 {
    1i128
        << u32::from(log2_side)
            .saturating_sub(level)
            .min(MAX_LOG2_SIDE)
}

/// How far a shape centred in a tile may reach outside it: half a side, rounded up.
fn extension(side: i128) -> i128 {
    side - side / 2
}

fn max_index(level: u32) -> i128 {
    ((1i128 << level.min(32)) - 1).min(i128::from(u32::MAX) - 1)
}

/// Places a box in a loose quadtree: the deepest level `d <= leaf_level` whose tile side
/// `2^(log2_side - d)` is at least the box's longest side (level 0 when none is), in the tile
/// containing the box's centre (clamped to the root square). `bbox` must be the shape's expanded
/// box, `rep_bbox(geometry.bbox(), rep)`, so every copy of a repeated shape lies within the tile's
/// loose bounds. Shapes whose centre is outside the root square are clamped into its edge tiles
/// and may then lie outside those bounds; the caller chooses a root that covers the cell.
pub fn tile_level_for(root: Point, log2_side: u8, leaf_level: u8, bbox: &Rect) -> TileKey {
    let extent = (i128::from(bbox.max.x) - i128::from(bbox.min.x))
        .max(i128::from(bbox.max.y) - i128::from(bbox.min.y));
    let mut level = 0;
    for d in 0..=u32::from(leaf_level) {
        if side(log2_side, d) >= extent {
            level = d;
        }
    }
    let s = side(log2_side, level);
    let cx = (i128::from(bbox.min.x) + i128::from(bbox.max.x)).div_euclid(2);
    let cy = (i128::from(bbox.min.y) + i128::from(bbox.max.y)).div_euclid(2);
    let index = |c: i128, origin: i64| {
        (c - i128::from(origin))
            .div_euclid(s)
            .clamp(0, max_index(level)) as u32
    };
    TileKey {
        level: level as u8,
        tx: index(cx, root.x),
        ty: index(cy, root.y),
    }
}

fn clamp_i64(v: i128) -> i64 {
    v.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64
}

/// The bounds of a tile extended by half a side (rounded up) on each side: every shape placed in
/// the tile lies inside. Coordinates beyond `i64` are clamped to it.
pub fn loose_tile_bounds(root: Point, log2_side: u8, key: TileKey) -> Rect {
    let s = side(log2_side, u32::from(key.level));
    let e = extension(s);
    let top = max_index(u32::from(key.level));
    let x0 = i128::from(root.x) + i128::from(key.tx).min(top) * s;
    let y0 = i128::from(root.y) + i128::from(key.ty).min(top) * s;
    Rect {
        min: Point::new(clamp_i64(x0 - e), clamp_i64(y0 - e)),
        max: Point::new(clamp_i64(x0 + s - 1 + e), clamp_i64(y0 + s - 1 + e)),
    }
}

/// The tile index ranges (x, then y) at `level` whose loose bounds meet `region`.
pub fn tiles_touching(
    root: Point,
    log2_side: u8,
    level: u8,
    region: &Rect,
) -> (Range<u32>, Range<u32>) {
    let s = side(log2_side, u32::from(level));
    let e = extension(s);
    let max = max_index(u32::from(level));
    let span = |lo: i64, hi: i64, origin: i64| {
        let first = (i128::from(lo) - i128::from(origin) - e)
            .div_euclid(s)
            .max(0);
        let last = (i128::from(hi) - i128::from(origin) + e)
            .div_euclid(s)
            .min(max);
        if first > last {
            0..0
        } else {
            first as u32..last as u32 + 1
        }
    };
    (
        span(region.min.x, region.max.x, root.x),
        span(region.min.y, region.max.y, root.y),
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// What one layer of a tile part holds, which is what a summary query answers.
pub struct TileSummary {
    /// Which layer.
    pub key: LayerKey,
    /// Shapes, expanded by repetition, saturating.
    pub count: u64,
    /// Sum of expanded shape bounding-box areas, saturating.
    pub area: u64,
}

#[derive(Debug)]
/// One tile part, compressed and ready to be written, with the summaries that describe it.
pub struct EncodedTile {
    /// The compressed bytes.
    pub data: Vec<u8>,
    /// How many bytes they inflate to.
    pub raw_len: u32,
    /// A CRC32 over the compressed bytes.
    pub crc32: u32,
    /// How many shapes the part holds.
    pub shape_count: u32,
    /// How many texts it holds.
    pub text_count: u32,
    /// One per layer the part touches, ascending by layer.
    pub summaries: Vec<TileSummary>,
    /// What decoding the part takes: `raw_len` and what its biggest record decodes to.
    pub footprint: u64,
}

/// The compressed coverage grids of a tile part's layers, in the order of its summaries, with
/// their CRC32.
pub type EncodedCoverage = (Vec<u8>, u32);

/// The coverage grids being built for one tile part.
struct Coverage {
    bounds: Rect,
    grids: BTreeMap<LayerKey, Accumulator>,
    /// Cleared when a shape lies outside the bounds.
    valid: bool,
}

#[derive(Default)]
struct Group {
    count: u64,
    /// The previous record's origin.
    prev: (i64, i64),
    buf: Vec<u8>,
}

impl Group {
    fn delta(&mut self, to: Point) -> (i64, i64) {
        let d = (
            to.x.wrapping_sub(self.prev.0),
            to.y.wrapping_sub(self.prev.1),
        );
        self.prev = (to.x, to.y);
        d
    }
}

/// What a record with `points` points and the repetition `rep` takes once decoded.
pub fn decoded_of(points: usize, rep: Option<&Rep>) -> u64 {
    let offsets = match rep {
        Some(Rep::Explicit(o)) => o.len(),
        _ => 0,
    };
    (points as u64 + offsets as u64) * size_of::<Point>() as u64
}

#[derive(Default)]
/// Shapes and texts gathered into one tile part, grouped by layer so that a summary
/// falls out of the encoding.
pub struct TileEncoder {
    /// Keyed `(layer, datatype, kind)`.
    groups: BTreeMap<(u64, u64, u8), Group>,
    summaries: BTreeMap<LayerKey, (u64, u128)>,
    shape_count: u64,
    text_count: u64,
    /// Bytes of record data appended to the groups so far (group headers not counted).
    buffered: u64,
    coverage: Option<Coverage>,
    /// The box of every copy of every shape so far; `None` before the first, and once a copy
    /// leaves `i64`.
    extent: Option<Rect>,
    extent_ok: bool,
    /// What the biggest record so far decodes to (its points and offsets, 16 bytes each).
    max_decoded: u64,
}

impl TileEncoder {
    /// An encoder holding nothing.
    pub fn new() -> TileEncoder {
        TileEncoder {
            extent_ok: true,
            ..TileEncoder::default()
        }
    }

    /// An encoder that also measures how much of the grid over the tile's loose bounds (see
    /// [`crate::coverage::grid_bounds`]) each layer covers; see [`crate::coverage`].
    pub fn with_coverage(loose: Rect) -> TileEncoder {
        TileEncoder {
            coverage: Some(Coverage {
                bounds: coverage::grid_bounds(&loose),
                grids: BTreeMap::new(),
                valid: true,
            }),
            ..TileEncoder::new()
        }
    }

    /// Adds a shape.
    pub fn shape(&mut self, s: &Shape) {
        let points = match &s.geometry {
            Geometry::Polygon(p) => p.len(),
            Geometry::Rect(_) => 0,
        };
        self.max_decoded = self.max_decoded.max(decoded_of(points, s.rep.as_ref()));
        let group = self
            .groups
            .entry((s.key.layer, s.key.datatype, 0))
            .or_default();
        group.count += 1;
        let before = group.buf.len();
        let buf_has_rep = s.rep.is_some();
        let props_tag = if s.properties.is_some() { HAS_PROPS } else { 0 };
        match &s.geometry {
            Geometry::Rect(r) => {
                group.buf.push(u8::from(buf_has_rep) << 1 | props_tag);
                let (dx, dy) = group.delta(r.min);
                put_svarint(&mut group.buf, dx);
                put_svarint(&mut group.buf, dy);
                put_uvarint(&mut group.buf, span(r.min.x, r.max.x));
                put_uvarint(&mut group.buf, span(r.min.y, r.max.y));
            }
            Geometry::Polygon(points) => {
                let manhattan = is_manhattan(points);
                group.buf.push(
                    POLYGON
                        | u8::from(buf_has_rep) << 1
                        | if manhattan { MANHATTAN } else { 0 }
                        | props_tag,
                );
                put_uvarint(&mut group.buf, points.len() as u64);
                if let Some(first) = points.first() {
                    let (dx, dy) = group.delta(*first);
                    put_svarint(&mut group.buf, dx);
                    put_svarint(&mut group.buf, dy);
                    for w in points.windows(2) {
                        if manhattan {
                            let step = manhattan_step(w[0], w[1]).expect("checked by is_manhattan");
                            put_uvarint(&mut group.buf, step);
                        } else {
                            put_svarint(&mut group.buf, w[1].x.wrapping_sub(w[0].x));
                            put_svarint(&mut group.buf, w[1].y.wrapping_sub(w[0].y));
                        }
                    }
                }
            }
        }
        if let Some(rep) = &s.rep {
            put_rep(&mut group.buf, rep);
        }
        if let Some(p) = s.properties {
            put_uvarint(&mut group.buf, u64::from(p.0));
        }
        self.buffered += (group.buf.len() - before) as u64;
        self.shape_count += 1;

        let bbox = s.geometry.bbox();
        if self.coverage.is_some() && self.extent_ok {
            match rep_bbox(&bbox, s.rep.as_ref()) {
                Some(whole) => {
                    self.extent = Some(self.extent.map_or(whole, |e| e.union(&whole)));
                }
                None => self.extent_ok = false,
            }
        }
        let copies = s.rep.as_ref().map_or(1, Rep::count);
        let area =
            u128::from(span(bbox.min.x, bbox.max.x)) * u128::from(span(bbox.min.y, bbox.max.y));
        let entry = self.summaries.entry(s.key).or_default();
        entry.0 = entry.0.saturating_add(copies);
        entry.1 = entry
            .1
            .saturating_add(area.saturating_mul(u128::from(copies)));
        if let Some(cov) = &mut self.coverage
            && cov.valid
        {
            if !cov.grids.contains_key(&s.key) && cov.grids.len() >= coverage::COVERAGE_MAX_LAYERS {
                // Too many layers to keep a grid for each: the part has none.
                cov.valid = false;
                cov.grids.clear();
                return;
            }
            let grid = cov
                .grids
                .entry(s.key)
                .or_insert_with(|| Accumulator::new(cov.bounds));
            cov.valid = grid.add_shape(&bbox, s.rep.as_ref());
        }
    }

    /// Adds a text label, whose string is already interned.
    pub fn text(&mut self, t: &TextItem, string_id: u32) {
        self.text_sized(t, string_id, t.string.len());
    }

    /// [`text`](Self::text) for a record whose string is not at hand, only its id and length: a
    /// reader copies the string, so its bytes are part of what the record decodes to.
    pub fn text_sized(&mut self, t: &TextItem, string_id: u32, string_len: usize) {
        self.max_decoded = self
            .max_decoded
            .max(decoded_of(0, t.rep.as_ref()) + string_len as u64);
        let group = self
            .groups
            .entry((t.key.layer, t.key.datatype, 1))
            .or_default();
        group.count += 1;
        let before = group.buf.len();
        put_uvarint(
            &mut group.buf,
            u64::from(string_id) << 2
                | u64::from(t.properties.is_some()) << 1
                | u64::from(t.rep.is_some()),
        );
        let (dx, dy) = group.delta(t.at);
        put_svarint(&mut group.buf, dx);
        put_svarint(&mut group.buf, dy);
        if let Some(rep) = &t.rep {
            put_rep(&mut group.buf, rep);
        }
        if let Some(p) = t.properties {
            put_uvarint(&mut group.buf, u64::from(p.0));
        }
        self.buffered += (group.buf.len() - before) as u64;
        self.text_count += 1;
    }

    /// The bytes of records held so far, in constant time; `raw_len` adds the group headers and
    /// is exact but walks the groups.
    pub fn buffered(&self) -> u64 {
        self.buffered
    }

    /// Whether nothing has been added.
    pub fn is_empty(&self) -> bool {
        self.shape_count + self.text_count == 0
    }

    /// The exact length of the raw stream so far.
    pub fn raw_len(&self) -> u64 {
        self.groups
            .iter()
            .map(|(&(layer, datatype, kind), g)| {
                (uvarint_len(layer)
                    + uvarint_len(datatype)
                    + uvarint_len(u64::from(kind))
                    + uvarint_len(g.count)
                    + g.buf.len()) as u64
            })
            .sum()
    }

    /// The part, compressed, with its summaries.
    pub fn finish(self) -> EncodedTile {
        self.finish_with_coverage().0
    }

    /// `finish`, and the coverage grids too; `None` for them when the encoder was not made with
    /// bounds, or a shape left them.
    pub fn finish_with_coverage(self) -> (EncodedTile, Option<EncodedCoverage>) {
        let (tile, coverage, _) = self.finish_all();
        (tile, coverage)
    }

    /// `finish_with_coverage`, and the fine grids of [`crate::coverage::encode_fine`] too; `None`
    /// for them when the encoder was not made with bounds or the part has fewer than
    /// `FINE_PART_MIN` shapes.
    pub fn finish_all(
        self,
    ) -> (
        EncodedTile,
        Option<EncodedCoverage>,
        Option<EncodedCoverage>,
    ) {
        let mut raw = Vec::with_capacity(self.raw_len() as usize);
        for (&(layer, datatype, kind), g) in &self.groups {
            put_uvarint(&mut raw, layer);
            put_uvarint(&mut raw, datatype);
            put_uvarint(&mut raw, u64::from(kind));
            put_uvarint(&mut raw, g.count);
            raw.extend_from_slice(&g.buf);
        }
        debug_assert!(
            raw.len() as u64 <= MAX_BLOCK_RAW,
            "the caller must split a tile before it passes MAX_BLOCK_RAW"
        );
        let fine = self.fine_grids(&raw);
        let (data, crc32) = compress(&raw);
        let coverage = self
            .coverage
            .filter(|c| c.valid && !c.grids.is_empty())
            .map(|c| {
                let grids: Vec<[u8; coverage::CELLS]> =
                    c.grids.values().map(Accumulator::quantise).collect();
                coverage::encode(&grids)
            });
        let footprint = raw.len() as u64 + self.max_decoded;
        let tile = EncodedTile {
            footprint,
            data,
            raw_len: u32::try_from(raw.len()).unwrap_or(u32::MAX),
            crc32,
            shape_count: u32::try_from(self.shape_count).unwrap_or(u32::MAX),
            text_count: u32::try_from(self.text_count).unwrap_or(u32::MAX),
            summaries: self
                .summaries
                .into_iter()
                .map(|(key, (count, area))| TileSummary {
                    key,
                    count,
                    area: u64::try_from(area).unwrap_or(u64::MAX),
                })
                .collect(),
        };
        (tile, coverage, fine)
    }

    /// The fine grids of the part's layers over the box of its shapes, measured by reading `raw`
    /// again.
    fn fine_grids(&self, raw: &[u8]) -> Option<EncodedCoverage> {
        let cov = self.coverage.as_ref().filter(|c| c.valid)?;
        let extent = self.extent.filter(|_| self.extent_ok)?;
        if self.shape_count < coverage::FINE_PART_MIN
            || self.summaries.len() > coverage::FINE_MAX_LAYERS
        {
            return None;
        }
        let bounds = coverage::grid_bounds(&extent);
        let mut grids: BTreeMap<LayerKey, Accumulator> = self
            .summaries
            .keys()
            .map(|&key| {
                (
                    key,
                    Accumulator::with_side(bounds, crate::format::FINE_GRID),
                )
            })
            .collect();
        if grids.is_empty() || cov.grids.len() != self.summaries.len() {
            return None;
        }
        let mut ok = true;
        decode_raw(raw, &|_| Ok(String::new()), &mut |e| {
            if let TileEntry::Shape(s) = e
                && let Some(grid) = grids.get_mut(&s.key)
            {
                ok &= grid.add_shape(&s.geometry.bbox(), s.rep.as_ref());
            }
            Control::Continue
        })
        .ok()?;
        if !ok {
            return None;
        }
        let layers: Vec<Vec<u8>> = grids.values().map(Accumulator::quantise_fine).collect();
        Some(coverage::encode_fine(&bounds, &layers))
    }
}

/// `Shape` tag bits.
const POLYGON: u8 = 1;
const HAS_REP: u8 = 2;
const MANHATTAN: u8 = 4;
const HAS_PROPS: u8 = 8;

/// The Manhattan step from `a` to `b` as `magnitude << 2 | direction`; `None` unless the step is
/// axis-parallel, not zero and short enough for the magnitude field.
fn manhattan_step(a: Point, b: Point) -> Option<u64> {
    let dx = i128::from(b.x) - i128::from(a.x);
    let dy = i128::from(b.y) - i128::from(a.y);
    let (magnitude, direction) = match (dx, dy) {
        (dx, 0) if dx > 0 => (dx, 0),
        (0, dy) if dy > 0 => (dy, 1),
        (dx, 0) if dx < 0 => (-dx, 2),
        (0, dy) if dy < 0 => (-dy, 3),
        _ => return None,
    };
    (magnitude < 1 << 62).then_some((magnitude as u64) << 2 | direction)
}

/// Whether the point list can be stored as Manhattan steps: every explicit step is a valid one and
/// the closing edge is axis-parallel.
fn is_manhattan(points: &[Point]) -> bool {
    let (Some(first), Some(last)) = (points.first(), points.last()) else {
        return false;
    };
    points.len() >= 4
        && (first.x == last.x || first.y == last.y)
        && points
            .windows(2)
            .all(|w| manhattan_step(w[0], w[1]).is_some())
}

/// The bytes a text record takes in a raw tile, near enough: a string id and a position delta.
pub const TEXT_RAW_LEN: u64 = 8;

/// About how many bytes `s` takes in a raw tile. The origin delta, which depends on the shapes
/// before it, is counted as four bytes. The build sizes leaf tiles by the sum of these, so this
/// must be a pure function of the shape.
pub fn shape_raw_len(s: &Shape) -> u64 {
    let geometry = match &s.geometry {
        Geometry::Rect(r) => {
            1 + 4
                + uvarint_len(span(r.min.x, r.max.x)) as u64
                + uvarint_len(span(r.min.y, r.max.y)) as u64
        }
        Geometry::Polygon(points) => {
            let manhattan = is_manhattan(points);
            1 + uvarint_len(points.len() as u64) as u64
                + 4
                + points
                    .windows(2)
                    .map(|w| {
                        if manhattan {
                            manhattan_step(w[0], w[1]).map_or(0, |v| uvarint_len(v) as u64)
                        } else {
                            (uvarint_len(zigzag(w[1].x.wrapping_sub(w[0].x)))
                                + uvarint_len(zigzag(w[1].y.wrapping_sub(w[0].y))))
                                as u64
                        }
                    })
                    .sum::<u64>()
        }
    };
    geometry
        + s.rep.as_ref().map_or(0, |rep| {
            let mut scratch = Vec::new();
            put_rep(&mut scratch, rep);
            scratch.len() as u64
        })
        + s.properties
            .map_or(0, |p| uvarint_len(u64::from(p.0)) as u64)
}

fn zigzag(v: i64) -> u64 {
    ((v << 1) ^ (v >> 63)) as u64
}

/// `hi - lo` for `lo <= hi`; wider than `i64`, so computed in `i128`.
fn span(lo: i64, hi: i64) -> u64 {
    (i128::from(hi) - i128::from(lo)).clamp(0, i128::from(u64::MAX)) as u64
}

fn put_pair(out: &mut Vec<u8>, p: Point) {
    put_svarint(out, p.x);
    put_svarint(out, p.y);
}

fn read_pair(r: &mut ByteReader) -> Result<Point, IndexError> {
    Ok(Point::new(r.svarint()?, r.svarint()?))
}

/// A repetition: kind byte, then its body.
pub(crate) fn put_rep(out: &mut Vec<u8>, rep: &Rep) {
    out.push(match rep {
        Rep::Grid { .. } => 0,
        Rep::Explicit(_) => 1,
    });
    put_rep_body(out, rep);
}

pub(crate) fn put_rep_body(out: &mut Vec<u8>, rep: &Rep) {
    match rep {
        Rep::Grid {
            cols,
            rows,
            col_step,
            row_step,
        } => {
            put_uvarint(out, *cols);
            put_uvarint(out, *rows);
            put_pair(out, *col_step);
            put_pair(out, *row_step);
        }
        Rep::Explicit(offsets) => {
            put_uvarint(out, offsets.len() as u64);
            for o in offsets {
                put_pair(out, *o);
            }
        }
    }
}

/// Takes `items` of `each` bytes from `left`, the bytes a decode may still allocate;
/// `BudgetExceeded` when they do not fit. Called before the allocation they pay for.
pub(crate) fn charge(
    left: &mut u64,
    items: usize,
    each: usize,
    what: &'static str,
) -> Result<(), IndexError> {
    let bytes = (items as u64).saturating_mul(each as u64);
    match left.checked_sub(bytes) {
        Some(rest) => {
            *left = rest;
            Ok(())
        }
        None => Err(IndexError::BudgetExceeded { what }),
    }
}

/// `read_rep_body` for a repetition with its kind byte first. `left` is what the decode may
/// still allocate.
pub(crate) fn read_rep(r: &mut ByteReader, left: &mut u64) -> Result<Rep, IndexError> {
    match r.u8()? {
        0 => read_rep_body(r, false, left),
        1 => read_rep_body(r, true, left),
        _ => Err(r.corrupt("unknown repetition kind")),
    }
}

/// Reads a repetition body. An explicit one's offsets are charged to `left` (16 bytes each)
/// before they are reserved, and then reserved exactly, so the list is neither bigger than the
/// charge nor grown by pushing.
pub(crate) fn read_rep_body(
    r: &mut ByteReader,
    explicit: bool,
    left: &mut u64,
) -> Result<Rep, IndexError> {
    if explicit {
        let n = r.count()?;
        charge(left, n, size_of::<Point>(), "decoded repetition offsets")?;
        let mut offsets = Vec::with_capacity(n);
        for _ in 0..n {
            offsets.push(read_pair(r)?);
        }
        Ok(Rep::Explicit(offsets))
    } else {
        Ok(Rep::Grid {
            cols: r.uvarint()?,
            rows: r.uvarint()?,
            col_step: read_pair(r)?,
            row_step: read_pair(r)?,
        })
    }
}

#[derive(Debug)]
/// One thing a decoded tile part holds.
pub enum TileEntry<'a> {
    /// A shape.
    Shape(&'a Shape),
    /// A text label.
    Text(&'a TextItem),
}

/// Verifies, inflates and decodes one tile, handing each record to `sink` until it says `Stop`.
/// `strings` resolves a text's string id.
pub fn decode_tile(
    data: &[u8],
    raw_len: u32,
    crc32: u32,
    strings: &dyn Fn(u32) -> Result<String, IndexError>,
    sink: &mut dyn FnMut(TileEntry<'_>) -> Control,
) -> Result<(), IndexError> {
    decode_tile_within(data, raw_len, crc32, DEFAULT_DECODE_BYTES, strings, sink)
}

/// [`decode_tile`] taking at most `budget` bytes for the tile: its inflated bytes (over the
/// budget is `BudgetExceeded` before anything is inflated), and then, for each shape or text in
/// turn, the points and offsets it decodes to, charged before they are reserved. What the sink
/// keeps of a record is its own to account for.
pub fn decode_tile_within(
    data: &[u8],
    raw_len: u32,
    crc32: u32,
    budget: u64,
    strings: &dyn Fn(u32) -> Result<String, IndexError>,
    sink: &mut dyn FnMut(TileEntry<'_>) -> Control,
) -> Result<(), IndexError> {
    let raw = inflate_within(data, raw_len, crc32, budget)?;
    decode_raw_within(&raw, budget - u64::from(raw_len), strings, sink)
}

/// Decodes the raw (inflated) bytes of a tile; see [`decode_tile`].
pub fn decode_raw(
    raw: &[u8],
    strings: &dyn Fn(u32) -> Result<String, IndexError>,
    sink: &mut dyn FnMut(TileEntry<'_>) -> Control,
) -> Result<(), IndexError> {
    let spare = DEFAULT_DECODE_BYTES.saturating_sub(raw.len() as u64);
    decode_raw_within(raw, spare, strings, sink)
}

/// [`decode_raw`] where each record may decode to at most `spare` bytes; see
/// [`decode_tile_within`].
pub fn decode_raw_within(
    raw: &[u8],
    spare: u64,
    strings: &dyn Fn(u32) -> Result<String, IndexError>,
    sink: &mut dyn FnMut(TileEntry<'_>) -> Control,
) -> Result<(), IndexError> {
    let mut r = ByteReader::new(raw);
    while r.remaining() > 0 {
        let key = LayerKey {
            layer: r.uvarint()?,
            datatype: r.uvarint()?,
        };
        let kind = r.uvarint()?;
        if kind > 1 {
            return Err(r.corrupt("unknown tile group kind"));
        }
        let count = r.count()?;
        let mut prev = Point::new(0, 0);
        for _ in 0..count {
            let control = match kind {
                0 => {
                    let shape = read_shape(&mut r, key, &mut prev, spare)?;
                    sink(TileEntry::Shape(&shape))
                }
                1 => {
                    let text = read_text(&mut r, key, &mut prev, strings, spare)?;
                    sink(TileEntry::Text(&text))
                }
                _ => unreachable!("kind was checked above"),
            };
            if control == Control::Stop {
                return Ok(());
            }
        }
    }
    Ok(())
}

fn read_origin(r: &mut ByteReader, prev: &mut Point) -> Result<Point, IndexError> {
    let dx = r.svarint()?;
    let dy = r.svarint()?;
    *prev = Point::new(prev.x.wrapping_add(dx), prev.y.wrapping_add(dy));
    Ok(*prev)
}

fn read_shape(
    r: &mut ByteReader,
    key: LayerKey,
    prev: &mut Point,
    mut left: u64,
) -> Result<Shape, IndexError> {
    let tag = r.u8()?;
    if tag > 15 || (tag & MANHATTAN != 0 && tag & POLYGON == 0) {
        return Err(r.corrupt("unknown shape tag"));
    }
    let geometry = if tag & POLYGON == 0 {
        let min = read_origin(r, prev)?;
        let width = r.uvarint()?;
        let height = r.uvarint()?;
        let far = |origin: i64, extent: u64| i64::try_from(i128::from(origin) + i128::from(extent));
        let (Ok(x), Ok(y)) = (far(min.x, width), far(min.y, height)) else {
            return Err(r.corrupt("rectangle extends past the coordinate range"));
        };
        Geometry::Rect(Rect {
            min,
            max: Point::new(x, y),
        })
    } else {
        let n = r.count()?;
        if n < 3 {
            return Err(r.corrupt("polygon with fewer than three points"));
        }
        charge(&mut left, n, size_of::<Point>(), "decoded polygon")?;
        let mut points = Vec::with_capacity(n);
        let mut at = read_origin(r, prev)?;
        points.push(at);
        for _ in 1..n {
            if tag & MANHATTAN != 0 {
                let v = r.uvarint()?;
                let (magnitude, direction) = ((v >> 2) as i64, v & 3);
                if magnitude == 0 {
                    return Err(r.corrupt("zero-length Manhattan step"));
                }
                let moved = match direction {
                    0 => at.x.checked_add(magnitude).map(|x| Point::new(x, at.y)),
                    1 => at.y.checked_add(magnitude).map(|y| Point::new(at.x, y)),
                    2 => at.x.checked_sub(magnitude).map(|x| Point::new(x, at.y)),
                    _ => at.y.checked_sub(magnitude).map(|y| Point::new(at.x, y)),
                };
                let Some(next) = moved else {
                    return Err(r.corrupt("Manhattan step past the coordinate range"));
                };
                at = next;
            } else {
                let dx = r.svarint()?;
                let dy = r.svarint()?;
                at = Point::new(at.x.wrapping_add(dx), at.y.wrapping_add(dy));
            }
            points.push(at);
        }
        Geometry::Polygon(points)
    };
    let rep = if tag & HAS_REP != 0 {
        Some(read_rep(r, &mut left)?)
    } else {
        None
    };
    let properties = if tag & HAS_PROPS != 0 {
        Some(read_property_ref(r)?)
    } else {
        None
    };
    Ok(Shape {
        key,
        geometry,
        rep,
        properties,
    })
}

fn read_text(
    r: &mut ByteReader,
    key: LayerKey,
    prev: &mut Point,
    strings: &dyn Fn(u32) -> Result<String, IndexError>,
    mut left: u64,
) -> Result<TextItem, IndexError> {
    let head = r.uvarint()?;
    let Ok(id) = u32::try_from(head >> 2) else {
        return Err(r.corrupt("string id out of range"));
    };
    let at = read_origin(r, prev)?;
    let rep = if head & 1 != 0 {
        Some(read_rep(r, &mut left)?)
    } else {
        None
    };
    let properties = if head & 2 != 0 {
        Some(read_property_ref(r)?)
    } else {
        None
    };
    let string = strings(id)?;
    // The string is already made (the caller refuses one over the budget before copying it);
    // charging it keeps the record's offsets within what is left of the same budget.
    charge(&mut left, string.len(), 1, "decoded text")?;
    Ok(TextItem {
        key,
        string,
        at,
        rep,
        properties,
    })
}

pub(crate) fn read_property_ref(r: &mut ByteReader) -> Result<PropertyRef, IndexError> {
    u32::try_from(r.uvarint()?)
        .map(PropertyRef)
        .map_err(|_| r.corrupt("property reference out of range"))
}

/// The expanded box a shape is placed by; `None` when a repetition leaves `i64`.
pub fn expanded_bbox(s: &Shape) -> Option<Rect> {
    rep_bbox(&s.geometry.bbox(), s.rep.as_ref())
}
