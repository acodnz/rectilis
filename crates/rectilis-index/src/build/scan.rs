// SPDX-License-Identifier: MIT OR Apache-2.0
//! Phase 2: one pass over the cells that reduces each to what the later phases need, with its
//! instances spilled to disk.
//!
//! A strict OASIS file is read cell by cell through `S_CELL_OFFSET` and a GDSII file structure by
//! structure through the spans of a sequential header scan; both run in parallel, 64 cells to a
//! chunk, one spill (a row of segment files) per chunk. A file that is not strict is read by one
//! sequential scan that writes a single spill (spec 6.3: no segmenting of a non-strict stream).
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ops::Range;
use std::path::PathBuf;

use rayon::prelude::*;
use rectilis_geom::{Point, Rect};
use rectilis_oasis::LayerName;

use super::budget::{
    CELL_BYTES, ChunkGuard, NUMBER_BYTES, NUMBER_SET_BYTES, TableBudget, counts_bytes, string_bytes,
};
use super::spill::{SpillBlocks, SpillWriter};
use super::{Ctx, Phase, Progress, check_cancel};
use crate::error::IndexError;
use crate::hash::content_hash_until;
use crate::model::{CancelFlag, Geometry, Instance, LayerKey, PropertyRef, Rep, rep_bbox};
use crate::observe::{
    BuildObserver, OBSERVED_BOXES, OBSERVED_INSTANCES, OBSERVED_OFFSETS, ScannedCell,
};
use crate::properties::{
    CellProperties, EncodedProperties, PropertyTables, RawProperty, encode_blocks,
};
use crate::source::{CellName, InstanceRaw, SkipCounts, SourceEvent, TextRaw};
use crate::tiles::{TEXT_RAW_LEN, decoded_of, shape_raw_len};

type Result<T> = std::result::Result<T, IndexError>;

/// What phase 4 holds for one instance of a cell: the decoded `Instance`, its entry in the
/// sort list and the spill and encoding buffers around them.
pub(super) const INSTANCE_BYTES: u64 =
    (std::mem::size_of::<Instance>() + std::mem::size_of::<(Rect, u32)>()) as u64 + 64;
/// What it holds for one explicit repetition offset: the 16-byte point in the decoded list and
/// up to seven transient copies of it (spill record, read-back, encoder input and output).
/// Measured at about 124 bytes on a ten-million-offset repetition.
pub(super) const OFFSET_BYTES: u64 = 8 * std::mem::size_of::<Point>() as u64;

/// The most bytes of instances one cell may charge: three quarters of the budget, the rest being
/// for the tables, the name interner and the mapped source's bookkeeping.
pub(super) fn instance_limit_bytes(memory_budget: u64) -> u64 {
    (memory_budget / 4 * 3).max(INSTANCE_BYTES)
}

/// How many elements of a cell are scanned between looks at the build's cancel flag.
const CANCEL_EVERY: u32 = 65_536;

/// What a scan watches for beside the cell's records: the cancel flag, whether anyone wants the
/// cell's first instances, and the observer that wants the boxes of its shapes (`None` unless it
/// asked for progressive geometry).
#[derive(Clone, Copy)]
struct Watch<'a> {
    cancel: Option<&'a CancelFlag>,
    observe: bool,
    boxes: Option<&'a dyn BuildObserver>,
}

/// Gives `boxes` to the observer and empties the buffer. An observer that panics is not allowed to
/// take the build with it.
fn hand_over(observer: &dyn BuildObserver, name: &CellName, boxes: &mut Vec<(LayerKey, Rect)>) {
    if boxes.is_empty() {
        return;
    }
    let reached = crate::source::reached();
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        observer.shape_boxes(name, reached, boxes);
    }));
    boxes.clear();
}

/// Repetitions of up to this many copies are handed to the observer copy by copy, as the index's
/// own coverage measures them.
const EXACT_COPIES: u64 = 16;
/// A bigger repetition is handed over as this many boxes along each side of its extent.
const SPREAD_SIDE: i128 = 8;

/// Calls `push` with the boxes that stand for a shape of box `base` under `rep`. A repetition of
/// many copies would take as long to expand as the file took to write, so it becomes
/// `SPREAD_SIDE` squared boxes over its extent, each a centred part of its square whose area is
/// an equal share of the copies' total (the shares are capped at the square, so overlapping
/// copies cannot count twice). Copies that leave the coordinate range are left out.
fn shape_boxes_of(
    key: LayerKey,
    base: &Rect,
    rep: Option<&Rep>,
    push: &mut dyn FnMut(LayerKey, Rect),
) {
    let Some(rep) = rep else {
        push(key, *base);
        return;
    };
    let copies = rep.count();
    if copies == 0 {
        // A grid of no rows or columns has no copies, however long the other side is.
        return;
    }
    let shifted = |ox: i128, oy: i128| -> Option<Rect> {
        let edge = |v: i64, o: i128| i64::try_from(i128::from(v).checked_add(o)?).ok();
        Some(Rect {
            min: Point::new(edge(base.min.x, ox)?, edge(base.min.y, oy)?),
            max: Point::new(edge(base.max.x, ox)?, edge(base.max.y, oy)?),
        })
    };
    if copies <= EXACT_COPIES {
        let mut put = |ox: i128, oy: i128| {
            if let Some(r) = shifted(ox, oy) {
                push(key, r);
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
                        );
                    }
                }
            }
            Rep::Explicit(offsets) => {
                for o in offsets {
                    put(i128::from(o.x), i128::from(o.y));
                }
            }
        }
        return;
    }
    let Some(hull) = rep_bbox(base, Some(rep)) else {
        return;
    };
    let metal = base.area() as f64 * copies as f64;
    if metal <= 0.0 {
        return;
    }
    let share = metal / (SPREAD_SIDE * SPREAD_SIDE) as f64;
    let edge = |lo: i64, hi: i64, i: i128| {
        i128::from(lo) + (i128::from(hi) - i128::from(lo)) * i / SPREAD_SIDE
    };
    for iy in 0..SPREAD_SIDE {
        for ix in 0..SPREAD_SIDE {
            let (x0, x1) = (
                edge(hull.min.x, hull.max.x, ix),
                edge(hull.min.x, hull.max.x, ix + 1),
            );
            let (y0, y1) = (
                edge(hull.min.y, hull.max.y, iy),
                edge(hull.min.y, hull.max.y, iy + 1),
            );
            let (w, h) = ((x1 - x0) as f64, (y1 - y0) as f64);
            if w <= 0.0 || h <= 0.0 {
                continue;
            }
            // The part of the square that carries `share`, with the square's proportions.
            let k = (share / (w * h)).min(1.0).sqrt();
            let (bw, bh) = (
                ((w * k).round() as i128).max(1),
                ((h * k).round() as i128).max(1),
            );
            let (bw, bh) = (bw.min(x1 - x0), bh.min(y1 - y0));
            let (cx, cy) = ((x0 + x1) / 2, (y0 + y1) / 2);
            let (lx, ly) = (cx - bw / 2, cy - bh / 2);
            if let (Ok(a), Ok(b), Ok(c), Ok(d)) = (
                i64::try_from(lx),
                i64::try_from(ly),
                i64::try_from(lx + bw),
                i64::try_from(ly + bh),
            ) {
                push(
                    key,
                    Rect {
                        min: Point::new(a, b),
                        max: Point::new(c, d),
                    },
                );
            }
        }
    }
}

/// Cells to a chunk (and so to a spill file) in the parallel paths.
const CHUNK: usize = 64;

/// Decides while a cell is scanned whether it will be tiled, so that the strings its texts need
/// can be kept for interning.
#[derive(Clone, Copy)]
pub(super) struct Qualify {
    pub all: bool,
    pub threshold: u64,
    pub bytes: u64,
}

impl Qualify {
    /// Whether a cell holding this much is tiled.
    ///
    /// Labels count towards the record threshold: a cell of a few shapes and millions of labels is
    /// read whole from the source by every query, as a cell of millions of shapes would be.
    ///
    /// And **what the cell holds counts on its own**, because that reasoning is about the cost of
    /// reading a cell whole and a record count only measures that cost for records of a settled
    /// size. Two hundred staircase polygons of two thousand points each are two hundred records,
    /// under any record threshold worth setting, and more than a megabyte of tile bytes; a query
    /// wanting one corner of such a cell read all of it. A record count bounds bytes no better
    /// than a polygon count bounds points, which is the same substitution the streaming query's
    /// budget was corrected for a day earlier.
    ///
    /// The figure compared is the cell's **raw tile bytes** and not what it decodes to, although
    /// decoding is most of what a query pays. Raw bytes is the unit the leaf sizing works in
    /// (`leaf_target_raw_bytes`), and tiling a cell helps only if the cell is then cut into more
    /// than one leaf - so the threshold has to speak the same language as the cut it asks for.
    /// A first attempt compared `decoded_total` and tiled a cell into a single leaf, which is
    /// tiling that buys nothing: a corner query read every byte the whole-cell query read. The
    /// threshold therefore belongs above `leaf_target_raw_bytes` and is documented against it.
    pub fn tiles(&self, shape_records: u64, text_records: u64, raw_bytes: u64) -> bool {
        self.all
            || shape_records.saturating_add(text_records) >= self.threshold
            || raw_bytes >= self.bytes
    }
}

/// What the later phases need to know of one cell.
pub(super) struct CellScan {
    pub name: CellName,
    /// The cell's bytes in the source.
    pub range: Range<u64>,
    /// The union of the cell's own shapes and texts, repetitions expanded.
    pub own_bbox: Option<Rect>,
    /// `(key, is_text) -> (records, expanded)`.
    pub counts: BTreeMap<(LayerKey, bool), (u64, u64)>,
    pub shape_records: u64,
    pub text_records: u64,
    /// About how many bytes the cell's shapes and texts take in raw tiles, saturating.
    pub tile_raw_bytes: u64,
    /// What the biggest record of the cell decodes to (see `tiles::decoded_of`), and what the cell
    /// decodes to altogether, for a reader that reads it from the source.
    pub max_record_decoded: u64,
    pub decoded_total: u64,
    pub instance_count: u64,
    /// Bytes phase 4 will hold for the cell's instances (`INSTANCE_BYTES`, `OFFSET_BYTES`).
    pub weight: u64,
    /// Distinct children as ids local to the chunk, ascending.
    pub children: Vec<u32>,
    pub chunk: u32,
    /// The cell's instances in its chunk's spill file.
    pub spill: Range<u64>,
    /// Distinct inline text strings; empty unless the cell will be tiled.
    pub texts: Vec<String>,
    /// Distinct text reference numbers, ascending: the entries of the file's textstring table
    /// the index has to keep, for a tiled cell's tiles and an untiled cell's reader alike.
    pub text_numbers: Vec<u64>,
    /// The properties of the cell and its elements.
    pub properties: HeldProperties,
}

/// A cell's properties while the build holds them: encoded as soon as every name they use is
/// known, or kept as read until the file's tables are (a file that is not strict may define
/// them after the cells).
pub(super) enum HeldProperties {
    None,
    /// The blocks `writer::push_property_block` takes.
    Encoded(Vec<EncodedProperties>),
    Raw(Vec<(Option<PropertyRef>, Vec<RawProperty>)>),
}

impl HeldProperties {
    fn of(
        raw: Vec<(Option<PropertyRef>, Vec<RawProperty>)>,
        tables: Option<&PropertyTables>,
    ) -> Self {
        if raw.is_empty() {
            return HeldProperties::None;
        }
        let refs = raw.iter().any(|(_, l)| l.iter().any(RawProperty::has_refs));
        match (refs, tables) {
            (true, None) => HeldProperties::Raw(raw),
            (_, tables) => {
                let none = PropertyTables::default();
                let p = resolve_all(raw, tables.unwrap_or(&none));
                HeldProperties::Encoded(encode_blocks(&p))
            }
        }
    }

    /// What holding them costs the cell tables, in bytes.
    fn bytes(&self) -> u64 {
        match self {
            HeldProperties::None => 0,
            HeldProperties::Encoded(blocks) => {
                blocks.iter().map(|b| b.data.len() as u64 + 64).sum()
            }
            HeldProperties::Raw(raw) => raw
                .iter()
                .map(|(_, l)| 48 + l.iter().map(raw_bytes).sum::<u64>())
                .sum(),
        }
    }

    /// The block, with the references of raw properties resolved through `tables`.
    pub fn finish(self, tables: &PropertyTables) -> HeldProperties {
        match self {
            HeldProperties::Raw(raw) => HeldProperties::of(raw, Some(tables)),
            other => other,
        }
    }
}

fn raw_bytes(p: &RawProperty) -> u64 {
    let name = match &p.name {
        crate::properties::RawName::Name(n) => n.len() as u64,
        crate::properties::RawName::Number(_) => 8,
    };
    64 + name + 32 * p.values.len() as u64
}

/// The cell's own properties and its elements', resolved, the elements in ascending ref order.
pub(super) fn resolve_all(
    raw: Vec<(Option<PropertyRef>, Vec<RawProperty>)>,
    tables: &PropertyTables,
) -> CellProperties {
    let mut out = CellProperties::default();
    for (owner, list) in raw {
        let list = list.iter().map(|p| p.resolve(tables));
        match owner {
            None => out.cell.extend(list),
            Some(r) => match out.elements.last_mut() {
                Some((last, l)) if *last == r => l.extend(list),
                _ => out.elements.push((r, list.collect())),
            },
        }
    }
    out.elements.sort_by_key(|(r, _)| *r);
    out
}

#[derive(Default)]
pub(super) struct Locals {
    names: HashMap<String, u32>,
    numbers: HashMap<u64, u32>,
    pub list: Vec<CellName>,
}

impl Locals {
    fn id(&mut self, c: &CellName) -> u32 {
        let existing = match c {
            CellName::Name(s) => self.names.get(s.as_str()).copied(),
            CellName::Number(n) => self.numbers.get(n).copied(),
        };
        if let Some(id) = existing {
            return id;
        }
        let id = self.list.len() as u32;
        match c {
            CellName::Name(s) => self.names.insert(s.clone(), id),
            CellName::Number(n) => self.numbers.insert(*n, id),
        };
        self.list.push(c.clone());
        id
    }
}

pub(super) fn label(c: &CellName) -> String {
    match c {
        CellName::Name(s) => s.clone(),
        CellName::Number(n) => format!("cell number {n}"),
    }
}

/// Accumulates one cell's events.
struct Acc<'a> {
    name: CellName,
    label: String,
    start: u64,
    own_bbox: Option<Rect>,
    counts: BTreeMap<(LayerKey, bool), (u64, u64)>,
    shape_records: u64,
    text_records: u64,
    tile_raw_bytes: u64,
    /// What the biggest record so far decodes to, and what all of them do.
    max_record_decoded: u64,
    decoded_total: u64,
    instance_count: u64,
    /// Bytes phase 4 will hold for the instances so far (`INSTANCE_BYTES`, `OFFSET_BYTES`).
    weight: u64,
    children: BTreeSet<u32>,
    seen_texts: HashSet<String>,
    texts: Vec<String>,
    /// What `texts` and `numbers` have been charged to `budget`.
    text_bytes: u64,
    numbers: HashSet<u64>,
    budget: &'a TableBudget,
    guard: &'a ChunkGuard<'a>,
    spill_start: u64,
    limit: u64,
    watch: Watch<'a>,
    /// Elements seen since the last look at the cancel flag.
    ticks: u32,
    /// The first instances, for an observer; `observed_offsets` counts their explicit offsets.
    observed: Vec<InstanceRaw>,
    observed_offsets: usize,
    observed_truncated: bool,
    /// The boxes of shapes not yet handed to the observer: a fixed buffer of `OBSERVED_BOXES`.
    boxes: Vec<(LayerKey, Rect)>,
    properties: Vec<(Option<PropertyRef>, Vec<RawProperty>)>,
    /// What `properties` has been charged to the chunk.
    property_bytes: u64,
}

impl<'a> Acc<'a> {
    fn new(
        name: CellName,
        start: u64,
        spill_start: u64,
        limit: u64,
        budget: &'a TableBudget,
        guard: &'a ChunkGuard<'a>,
        watch: Watch<'a>,
    ) -> Acc<'a> {
        Acc {
            label: label(&name),
            name,
            start,
            own_bbox: None,
            counts: BTreeMap::new(),
            shape_records: 0,
            text_records: 0,
            tile_raw_bytes: 0,
            max_record_decoded: 0,
            decoded_total: 0,
            instance_count: 0,
            weight: 0,
            children: BTreeSet::new(),
            seen_texts: HashSet::new(),
            texts: Vec::new(),
            text_bytes: 0,
            numbers: HashSet::new(),
            budget,
            guard,
            spill_start,
            limit,
            watch,
            ticks: 0,
            observed: Vec::new(),
            observed_offsets: 0,
            observed_truncated: false,
            // Grown as boxes come, and handed over at `OBSERVED_BOXES`, so it never holds more.
            boxes: Vec::new(),
            properties: Vec::new(),
            property_bytes: 0,
        }
    }

    /// Hands the buffered boxes to the observer.
    fn flush_boxes(&mut self) {
        if let Some(observer) = self.watch.boxes {
            hand_over(observer, &self.name, &mut self.boxes);
        }
    }

    /// Puts the boxes of a shape in the buffer, handing it over whenever it is full: the buffer
    /// never grows past `OBSERVED_BOXES`.
    fn watch_shape(&mut self, key: LayerKey, base: &Rect, rep: Option<&Rep>) {
        let Some(observer) = self.watch.boxes else {
            return;
        };
        let (name, boxes) = (&self.name, &mut self.boxes);
        shape_boxes_of(key, base, rep, &mut |k, r| {
            boxes.push((k, r));
            if boxes.len() >= OBSERVED_BOXES {
                hand_over(observer, name, boxes);
            }
        });
    }

    /// The instances kept for an observer, and whether the cell places more. The shape boxes
    /// left over are handed to the observer first, so that it has them before the cell's end.
    fn take_observed(&mut self) -> (Vec<InstanceRaw>, bool) {
        self.flush_boxes();
        (std::mem::take(&mut self.observed), self.observed_truncated)
    }

    /// Keeps `i` for an observer while the cell's first instances fit the caps.
    fn observe(&mut self, i: InstanceRaw) {
        if self.observed_truncated {
            return;
        }
        let offsets = match &i.rep {
            Some(Rep::Explicit(o)) => o.len(),
            _ => 0,
        };
        if self.observed.len() >= OBSERVED_INSTANCES
            || self.observed_offsets.saturating_add(offsets) > OBSERVED_OFFSETS
        {
            self.observed_truncated = true;
            return;
        }
        self.observed_offsets += offsets;
        self.observed.push(i);
    }

    fn overflow(&self) -> IndexError {
        IndexError::CoordinateOverflow {
            cell: self.label.clone(),
        }
    }

    fn grow(&mut self, expanded: Rect) {
        self.own_bbox = Some(match self.own_bbox {
            Some(b) => b.union(&expanded),
            None => expanded,
        });
    }

    fn event(
        &mut self,
        e: SourceEvent,
        spill: &mut SpillWriter,
        locals: &mut Locals,
    ) -> Result<()> {
        self.ticks += 1;
        if self.ticks >= CANCEL_EVERY {
            self.ticks = 0;
            check_cancel(self.watch.cancel)?;
        }
        match e {
            SourceEvent::Shape(s) => {
                let base = s.geometry.bbox();
                let expanded = rep_bbox(&base, s.rep.as_ref()).ok_or_else(|| self.overflow())?;
                self.grow(expanded);
                self.watch_shape(s.key, &base, s.rep.as_ref());
                let copies = s.rep.as_ref().map_or(1, |r| r.count());
                let c = self.counts.entry((s.key, false)).or_default();
                c.0 += 1;
                c.1 = c.1.saturating_add(copies);
                self.shape_records += 1;
                self.tile_raw_bytes = self.tile_raw_bytes.saturating_add(shape_raw_len(&s));
                let points = match &s.geometry {
                    Geometry::Polygon(p) => p.len(),
                    Geometry::Rect(_) => 0,
                };
                let decoded = decoded_of(points, s.rep.as_ref());
                self.max_record_decoded = self.max_record_decoded.max(decoded);
                self.decoded_total = self
                    .decoded_total
                    .saturating_add(decoded + size_of::<crate::model::Shape>() as u64);
            }
            SourceEvent::Text(t) => {
                self.text(&t)?;
            }
            SourceEvent::Instance(i) => {
                self.instance_count += 1;
                self.weight = self.weight.saturating_add(match &i.rep {
                    Some(Rep::Explicit(offsets)) => INSTANCE_BYTES
                        .saturating_add((offsets.len() as u64).saturating_mul(OFFSET_BYTES)),
                    _ => INSTANCE_BYTES,
                });
                if self.weight > self.limit {
                    // Reported in instances' worth of memory.
                    return Err(IndexError::TooManyInstances {
                        cell: self.label.clone(),
                        count: self.weight / INSTANCE_BYTES,
                        limit: self.limit / INSTANCE_BYTES,
                    });
                }
                let local = locals.id(&i.child);
                self.children.insert(local);
                spill.instance(local, &i.placement, i.rep.as_ref(), i.properties)?;
                if self.watch.observe {
                    self.observe(i);
                }
            }
            SourceEvent::Properties { owner, list } => {
                let bytes = 48 + list.iter().map(raw_bytes).sum::<u64>();
                self.guard.grow(bytes)?;
                self.property_bytes += bytes;
                self.properties.push((owner, list));
            }
            SourceEvent::CellStart { .. } | SourceEvent::CellEnd { .. } => {}
        }
        Ok(())
    }

    fn text(&mut self, t: &TextRaw) -> Result<()> {
        let at = Rect {
            min: t.at,
            max: t.at,
        };
        let expanded = rep_bbox(&at, t.rep.as_ref()).ok_or_else(|| self.overflow())?;
        self.grow(expanded);
        let copies = t.rep.as_ref().map_or(1, |r| r.count());
        let c = self.counts.entry((t.key, true)).or_default();
        c.0 += 1;
        c.1 = c.1.saturating_add(copies);
        self.text_records += 1;
        self.tile_raw_bytes = self.tile_raw_bytes.saturating_add(TEXT_RAW_LEN);
        let string = match &t.string {
            CellName::Name(s) => s.len() as u64,
            CellName::Number(_) => 0,
        };
        let decoded = decoded_of(0, t.rep.as_ref()) + string;
        self.max_record_decoded = self.max_record_decoded.max(decoded);
        self.decoded_total = self
            .decoded_total
            .saturating_add(decoded + size_of::<crate::model::TextItem>() as u64);
        match &t.string {
            CellName::Name(s) => {
                if !self.seen_texts.contains(s) {
                    let bytes = string_bytes(s.len());
                    self.guard.grow(bytes)?;
                    self.text_bytes += bytes;
                    self.seen_texts.insert(s.clone());
                    self.texts.push(s.clone());
                }
            }
            CellName::Number(n) => {
                if self.numbers.insert(*n) {
                    self.guard.grow(NUMBER_SET_BYTES)?;
                    self.text_bytes += NUMBER_SET_BYTES;
                }
            }
        }
        Ok(())
    }

    /// The cell's record, with what it keeps charged. A cell that will not be tiled keeps none of
    /// its label strings: its reader finds them in the source.
    fn finish(
        self,
        end: u64,
        chunk: u32,
        spill_end: u64,
        qualify: Qualify,
        tables: Option<&PropertyTables>,
    ) -> Result<CellScan> {
        let tiled = qualify.tiles(self.shape_records, self.text_records, self.tile_raw_bytes);
        let properties = HeldProperties::of(self.properties, tables);
        self.guard.release(self.property_bytes, None);
        let mut kept =
            counts_bytes(self.counts.len()) + self.children.len() as u64 * 4 + properties.bytes();
        let mut numbers: Vec<u64> = self.numbers.into_iter().collect();
        numbers.sort_unstable();
        kept += numbers.len() as u64 * NUMBER_BYTES;
        self.guard
            .release(self.text_bytes, (!tiled).then_some(self.text_bytes));
        let texts = if tiled {
            kept += self
                .texts
                .iter()
                .map(|s| string_bytes(s.len()))
                .sum::<u64>();
            self.texts
        } else {
            Vec::new()
        };
        self.budget.charge(kept, "cell tables")?;
        Ok(CellScan {
            name: self.name,
            range: self.start..end.max(self.start),
            own_bbox: self.own_bbox,
            counts: self.counts,
            shape_records: self.shape_records,
            text_records: self.text_records,
            tile_raw_bytes: self.tile_raw_bytes,
            max_record_decoded: self.max_record_decoded,
            decoded_total: self.decoded_total,
            instance_count: self.instance_count,
            weight: self.weight,
            children: self.children.into_iter().collect(),
            chunk,
            spill: self.spill_start..spill_end,
            texts,
            text_numbers: numbers,
            properties,
        })
    }
}

/// Everything phase 2 hands on.
pub(super) struct Scanned {
    pub cells: Vec<CellScan>,
    /// Per chunk, the names its local child ids stand for.
    pub chunks: Vec<Vec<CellName>>,
    /// Per chunk, where the blocks of its spill file are.
    pub spills: Vec<SpillBlocks>,
    /// The OASIS cellname table as `(name, reference number)`.
    pub cell_numbers: Vec<(String, u64)>,
    /// Cell names a strict file lists but never defines.
    pub listed_only: Vec<String>,
    /// The OASIS textstring table as `(reference number, string)`.
    pub texts: Vec<(u64, String)>,
    /// The OASIS LAYERNAME records in file order; empty for GDSII.
    pub layer_names: Vec<LayerName>,
    pub meters_per_dbu: f64,
    pub user_units_per_dbu: f64,
    pub skipped: SkipCounts,
    pub cblock: bool,
    pub hash: [u8; 16],
    /// The file's own properties, as read.
    pub file_properties: Vec<RawProperty>,
    /// What resolves the properties that name PROPNAME or PROPSTRING records by number.
    pub property_tables: PropertyTables,
}

/// What the layer names of a file are charged to the tables.
fn layer_names_bytes(names: &[LayerName]) -> u64 {
    names.iter().map(|n| string_bytes(n.name.len()) + 48).sum()
}

pub(super) fn spill_path(ctx: &Ctx, chunk: u32) -> PathBuf {
    ctx.work.join(format!("inst.{chunk}"))
}

struct Task {
    name: String,
    range: Range<u64>,
}

struct ChunkResult {
    spill: SpillBlocks,
    cells: Vec<CellScan>,
    locals: Vec<CellName>,
    skipped: SkipCounts,
    cblock: bool,
}

fn add(into: &mut SkipCounts, more: &SkipCounts) {
    into.degenerate_shapes += more.degenerate_shapes;
    into.xgeometry += more.xgeometry;
    into.nodes += more.nodes;
    into.extensions += more.extensions;
}

fn instance_limit(ctx: &Ctx) -> u64 {
    instance_limit_bytes(ctx.opts.memory_budget)
}

fn watch_of<'a>(ctx: &'a Ctx) -> Watch<'a> {
    Watch {
        cancel: ctx.opts.cancel.as_ref(),
        observe: ctx.observer.observes_cells(),
        boxes: ctx.observer.wants_progressive().then_some(ctx.observer),
    }
}

/// Hands a scanned cell to the build's observer. An observer that panics is not allowed to take
/// the build with it.
fn tell_observer(ctx: &Ctx, scan: &CellScan, instances: &[InstanceRaw], truncated: bool) {
    if !ctx.observer.observes_cells() {
        return;
    }
    let mut layers: Vec<LayerKey> = scan.counts.keys().map(|&(key, _)| key).collect();
    layers.dedup();
    let cell = ScannedCell {
        name: &scan.name,
        source_range: scan.range.clone(),
        own_bbox: scan.own_bbox,
        shape_records: scan.shape_records,
        layers: &layers,
        instances,
        instances_truncated: truncated,
    };
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        ctx.observer.cell(&cell);
    }));
}

fn scan_chunk(
    ctx: &Ctx,
    chunk: u32,
    tasks: &[Task],
    qualify: Qualify,
    tables: &PropertyTables,
) -> Result<ChunkResult> {
    let mut spill = SpillWriter::create(
        &spill_path(ctx, chunk),
        ctx.meter.clone(),
        ctx.opts.cancel.clone(),
    )?;
    let mut locals = Locals::default();
    let mut cells = Vec::with_capacity(tasks.len());
    let mut skipped = SkipCounts::default();
    let mut cblock = false;
    let limit = instance_limit(ctx);
    let guard = ctx.tables.enter(chunk);
    let watch = watch_of(ctx);
    for t in tasks {
        check_cancel(watch.cancel)?;
        let mut acc: Option<Acc> = None;
        let info = ctx
            .src
            .read_cell(&t.name, t.range.clone(), &mut |ev| match ev {
                SourceEvent::CellStart { offset, .. } => {
                    acc = Some(Acc::new(
                        CellName::Name(t.name.clone()),
                        offset,
                        spill.pos(),
                        limit,
                        ctx.tables,
                        &guard,
                        watch,
                    ));
                    Ok(())
                }
                SourceEvent::CellEnd { end } => {
                    let mut a = acc.take().ok_or_else(no_cell)?;
                    let (instances, truncated) = a.take_observed();
                    let scan = a.finish(end, chunk, spill.pos(), qualify, Some(tables))?;
                    tell_observer(ctx, &scan, &instances, truncated);
                    cells.push(scan);
                    Ok(())
                }
                other => acc
                    .as_mut()
                    .ok_or_else(no_cell)?
                    .event(other, &mut spill, &mut locals),
            })?;
        add(&mut skipped, &info.skipped);
        cblock |= info.cblock_seen;
    }
    let spill = spill.finish()?;
    ctx.tables.charge(
        locals.list.iter().map(local_bytes).sum::<u64>(),
        "cell tables",
    )?;
    Ok(ChunkResult {
        spill,
        cells,
        locals: locals.list,
        skipped,
        cblock,
    })
}

/// What a name a chunk's cells place holds for the rest of the build: in the chunk's lists, in
/// the hierarchy's resolved names and in its map to cell ids.
fn local_bytes(c: &CellName) -> u64 {
    match c {
        CellName::Name(s) => string_bytes(s.len()) + 16,
        CellName::Number(_) => 64,
    }
}

fn no_cell() -> IndexError {
    IndexError::Unsupported("the source delivered an element outside a cell".to_string())
}

pub(super) fn scan_cells(
    ctx: &Ctx,
    qualify: Qualify,
    progress: &mut dyn FnMut(Progress),
) -> Result<Scanned> {
    let hash = ctx
        .pool
        .install(|| content_hash_until(ctx.mapped.bytes(), ctx.opts.cancel.as_ref()))
        .ok_or(IndexError::Cancelled)?;
    ctx.mapped.release(0..ctx.mapped.len());

    let mut out = Scanned {
        cells: Vec::new(),
        chunks: Vec::new(),
        spills: Vec::new(),
        cell_numbers: Vec::new(),
        listed_only: Vec::new(),
        texts: Vec::new(),
        layer_names: Vec::new(),
        meters_per_dbu: 0.0,
        user_units_per_dbu: 0.0,
        skipped: SkipCounts::default(),
        cblock: false,
        hash,
        file_properties: Vec::new(),
        property_tables: PropertyTables::default(),
    };

    let mut tasks: Vec<Task> = Vec::new();
    let parallel = if let Some(spans) = ctx.src.gds_spans()? {
        let (m, u) = ctx.src.units()?;
        out.meters_per_dbu = m;
        out.user_units_per_dbu = u;
        tasks = spans
            .into_iter()
            .map(|s| Task {
                name: s.name,
                range: s.range,
            })
            .collect();
        reserve_cells(ctx, &tasks)?;
        true
    } else if let Some(cells) = ctx.src.strict_cells()? {
        let (numbers, held) = ctx.src.strict_cell_numbers()?.ok_or_else(|| {
            IndexError::Unsupported("the strict OASIS name tables are missing".to_string())
        })?;
        ctx.tables.charge(held, "OASIS name tables")?;
        let (m, u) = ctx.src.units()?;
        out.meters_per_dbu = m;
        out.user_units_per_dbu = u;
        out.cell_numbers = numbers;
        out.layer_names = ctx.src.strict_layer_names()?.unwrap_or_default();
        out.property_tables = ctx.src.strict_property_tables()?.unwrap_or_default();
        out.file_properties = ctx.src.file_properties()?;
        ctx.tables
            .charge(layer_names_bytes(&out.layer_names), "cell tables")?;
        for (name, offset) in cells {
            match offset {
                Some(o) => tasks.push(Task { name, range: o..o }),
                None => out.listed_only.push(name),
            }
        }
        ctx.tables.charge(
            out.listed_only
                .iter()
                .map(|n| string_bytes(n.len()))
                .sum::<u64>(),
            "cell tables",
        )?;
        reserve_cells(ctx, &tasks)?;
        true
    } else {
        false
    };

    if parallel {
        scan_parallel(ctx, qualify, progress, tasks, &mut out)?;
    } else {
        scan_sequential(ctx, qualify, progress, &mut out)?;
    }
    ctx.tables.check_transient()?;
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        ctx.observer.names(&out.cell_numbers);
    }));
    Ok(out)
}

/// Charges what the cells about to be scanned will hold, before any is scanned: a layout whose
/// tables do not fit is refused now, with the figure it needs.
fn reserve_cells(ctx: &Ctx, tasks: &[Task]) -> Result<()> {
    let names: u64 = tasks.iter().map(|t| string_bytes(t.name.len())).sum();
    ctx.tables.reserve(
        (tasks.len() as u64)
            .saturating_mul(CELL_BYTES)
            .saturating_add(names),
        "cell tables",
    )
}

fn scan_parallel(
    ctx: &Ctx,
    qualify: Qualify,
    progress: &mut dyn FnMut(Progress),
    tasks: Vec<Task>,
    out: &mut Scanned,
) -> Result<()> {
    let total = tasks.len() as u64;
    progress(Progress {
        phase: Phase::Scan,
        done: 0,
        total,
    });
    let chunks: Vec<&[Task]> = tasks.chunks(CHUNK).collect();
    let group = (ctx.pool.current_num_threads() * 4).max(1);
    let mut done = 0u64;
    for (g, batch) in chunks.chunks(group).enumerate() {
        check_cancel(ctx.opts.cancel.as_ref())?;
        let base = g * group;
        let results: Vec<ChunkResult> = ctx.pool.install(|| {
            batch
                .par_iter()
                .enumerate()
                .map(|(i, tasks)| {
                    scan_chunk(ctx, (base + i) as u32, tasks, qualify, &out.property_tables)
                })
                .collect::<Result<Vec<_>>>()
        })?;
        for (tasks, r) in batch.iter().zip(results) {
            done += tasks.len() as u64;
            add(&mut out.skipped, &r.skipped);
            out.cblock |= r.cblock;
            out.chunks.push(r.locals);
            out.spills.push(r.spill);
            for c in &r.cells {
                ctx.mapped
                    .release(c.range.start as usize..c.range.end as usize);
            }
            out.cells.extend(r.cells);
            for t in *tasks {
                ctx.mapped
                    .release(t.range.start as usize..t.range.end as usize);
            }
        }
        progress(Progress {
            phase: Phase::Scan,
            done,
            total,
        });
    }
    Ok(())
}

fn scan_sequential(
    ctx: &Ctx,
    qualify: Qualify,
    progress: &mut dyn FnMut(Progress),
    out: &mut Scanned,
) -> Result<()> {
    let mut spill = SpillWriter::create(
        &spill_path(ctx, 0),
        ctx.meter.clone(),
        ctx.opts.cancel.clone(),
    )?;
    let watch = watch_of(ctx);
    let mut locals = Locals::default();
    let mut acc: Option<Acc> = None;
    let mut cells: Vec<CellScan> = Vec::new();
    let limit = instance_limit(ctx);
    let guard = ctx.tables.enter(0);
    let total = ctx.mapped.len() as u64;
    progress(Progress {
        phase: Phase::Scan,
        done: 0,
        total,
    });
    let mut released = 0u64;
    let tables = ctx.src.scan(&mut |ev| match ev {
        SourceEvent::CellStart { name, offset } => {
            check_cancel(watch.cancel)?;
            let held = CELL_BYTES
                + match &name {
                    CellName::Name(s) => string_bytes(s.len()),
                    CellName::Number(_) => 0,
                };
            ctx.tables.charge(held, "cell tables")?;
            acc = Some(Acc::new(
                name,
                offset,
                spill.pos(),
                limit,
                ctx.tables,
                &guard,
                watch,
            ));
            Ok(())
        }
        SourceEvent::CellEnd { end } => {
            let mut a = acc.take().ok_or_else(no_cell)?;
            let (instances, truncated) = a.take_observed();
            let scan = a.finish(end, 0, spill.pos(), qualify, None)?;
            tell_observer(ctx, &scan, &instances, truncated);
            cells.push(scan);
            if end.saturating_sub(released) >= 64 << 20 {
                ctx.mapped.release(released as usize..end as usize);
                released = end;
                progress(Progress {
                    phase: Phase::Scan,
                    done: end,
                    total,
                });
            }
            Ok(())
        }
        other => acc
            .as_mut()
            .ok_or_else(no_cell)?
            .event(other, &mut spill, &mut locals),
    })?;
    out.spills.push(spill.finish()?);
    ctx.tables.charge(tables.name_bytes, "OASIS name tables")?;
    ctx.tables.charge(
        locals.list.iter().map(local_bytes).sum::<u64>(),
        "cell tables",
    )?;
    out.meters_per_dbu = tables.meters_per_dbu;
    out.user_units_per_dbu = tables.user_units_per_dbu;
    out.cell_numbers = tables.cells;
    out.texts = tables.texts;
    ctx.tables
        .charge(layer_names_bytes(&tables.layer_names), "cell tables")?;
    out.layer_names = tables.layer_names;
    out.file_properties = tables.file_properties;
    out.property_tables = tables.property_tables;
    out.skipped = tables.skipped;
    out.cblock = tables.cblock_seen;
    out.chunks.push(locals.list);
    out.cells = cells;
    progress(Progress {
        phase: Phase::Scan,
        done: total,
        total,
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn boxes(key: LayerKey, base: Rect, rep: Option<&Rep>) -> Vec<Rect> {
        let mut out = Vec::new();
        shape_boxes_of(key, &base, rep, &mut |_, r| out.push(r));
        out
    }

    const K: LayerKey = LayerKey {
        layer: 1,
        datatype: 0,
    };

    fn rect(x: i64, y: i64, w: i64, h: i64) -> Rect {
        Rect {
            min: Point::new(x, y),
            max: Point::new(x + w, y + h),
        }
    }

    #[test]
    fn a_shape_without_repetition_is_its_box() {
        assert_eq!(boxes(K, rect(3, 4, 5, 6), None), vec![rect(3, 4, 5, 6)]);
    }

    #[test]
    fn a_few_copies_are_each_a_box() {
        let rep = Rep::Grid {
            cols: 4,
            rows: 3,
            col_step: Point::new(10, 0),
            row_step: Point::new(0, 20),
        };
        let got = boxes(K, rect(0, 0, 5, 5), Some(&rep));
        assert_eq!(got.len(), 12);
        assert!(got.contains(&rect(30, 40, 5, 5)));
        let explicit = Rep::Explicit(vec![Point::new(-7, 2), Point::new(100, 100)]);
        assert_eq!(
            boxes(K, rect(0, 0, 1, 1), Some(&explicit)),
            vec![rect(-7, 2, 1, 1), rect(100, 100, 1, 1)]
        );
    }

    #[test]
    fn many_copies_become_a_bounded_number_of_boxes_of_the_same_total_area() {
        let rep = Rep::Grid {
            cols: 1_000_000,
            rows: 1_000,
            col_step: Point::new(40, 0),
            row_step: Point::new(0, 40),
        };
        let base = rect(0, 0, 10, 10);
        let got = boxes(K, base, Some(&rep));
        assert!(got.len() as i128 <= SPREAD_SIDE * SPREAD_SIDE);
        let total: f64 = got.iter().map(|r| r.area() as f64).sum();
        let metal = base.area() as f64 * 1e9;
        assert!(
            (total - metal).abs() / metal < 0.01,
            "{total} against {metal}"
        );
        let hull = rep_bbox(&base, Some(&rep)).unwrap();
        assert!(got.iter().all(|r| hull.intersection(r) == Some(*r)));
    }

    #[test]
    fn overlapping_copies_cannot_count_more_than_the_extent() {
        let rep = Rep::Grid {
            cols: 100,
            rows: 100,
            col_step: Point::new(1, 0),
            row_step: Point::new(0, 1),
        };
        let base = rect(0, 0, 50, 50);
        let hull = rep_bbox(&base, Some(&rep)).unwrap();
        let total: f64 = boxes(K, base, Some(&rep))
            .iter()
            .map(|r| r.area() as f64)
            .sum();
        assert!(total <= hull.area() as f64 * 1.001);
    }

    #[test]
    fn a_grid_with_no_copies_hands_over_nothing_without_looping() {
        for (cols, rows) in [(u64::MAX, 0), (0, u64::MAX), (0, 0)] {
            let rep = Rep::Grid {
                cols,
                rows,
                col_step: Point::new(1, 0),
                row_step: Point::new(0, 1),
            };
            assert!(boxes(K, rect(0, 0, 5, 5), Some(&rep)).is_empty());
        }
    }

    #[test]
    fn copies_that_leave_the_coordinate_range_are_left_out() {
        let rep = Rep::Explicit(vec![Point::new(0, 0), Point::new(i64::MAX, 0)]);
        assert_eq!(
            boxes(K, rect(0, 0, 5, 5), Some(&rep)),
            vec![rect(0, 0, 5, 5)]
        );
        let far = Rep::Grid {
            cols: 100,
            rows: 100,
            col_step: Point::new(i64::MAX / 4, 0),
            row_step: Point::new(0, i64::MAX / 4),
        };
        // The extent does not fit: nothing is handed over, and nothing panics.
        assert!(boxes(K, rect(0, 0, 5, 5), Some(&far)).len() <= 64);
    }
}
