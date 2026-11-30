// SPDX-License-Identifier: MIT OR Apache-2.0
//! The skeleton: a preview of a layout that exists before its index does.
//!
//! A [`Skeleton`] maps a layout and learns what it can without reading cells:
//! - strict OASIS (`SkeletonKind::Strict`): every cell name, its `S_CELL_OFFSET` and its
//!   `S_BOUNDING_BOX` from the name tables alone;
//! - GDSII (`SkeletonKind::Gds`): the header only; cells come from the spans of one sequential
//!   scan, which a later stage makes;
//! - any other OASIS, and a gzip-wrapped file of either format (`SkeletonKind::Sequential`): the
//!   START record or the GDSII header only. Such a file is never split or read in segments (for
//!   OASIS, the patent boundary in `CONTRIBUTING.md`; for gzip, nothing can be read without
//!   inflating everything before it); its cells arrive from the one sequential scan of a build.
//!
//! What it knows lives in a [`SkeletonSnapshot`]: cells in chunks of [`CHUNK`] behind `Arc`s, with
//! their placements behind `Arc`s too, so a change copies only the chunks it touches and a
//! snapshot a tile still holds is never altered. [`SkeletonBuilder`] makes one without a file and
//! [`SkeletonEdit`] changes one. A snapshot answers the flat form of a [`Query`] with the boxes of
//! the cells it has not decoded, which is the outline of a layout, and walks the placements of
//! the cells it has.
//!
//! Memory: charges come from the size of what is held ([`cell_cost`], [`placement_cost`]; an
//! explicit repetition adds the size of a point for each offset). Past the budget, placements are dropped and
//! [`SkeletonSnapshot::truncated`] is set; a cell's name is always kept. The chunks an edit
//! copies are charged to the budget while the edit runs.
//!
//! A build's scan can fill a skeleton as it goes (`impl BuildObserver for Skeleton`, for the
//! `Sequential` kind): the cells a scan finishes arrive in batches, with their boxes, layers and
//! first instances, and are put in a new snapshot at most every 100 ms or so.
//!
//! Progressive geometry (`progress` module): a build also tells a skeleton of every kind the
//! coverage its scan gathers of a big cell's shapes ([`ScanCoverage`]) and, once a cell's tiles are
//! written, where to read them; a cell is drawn from the first of its written tiles, its decoded
//! content, its scan coverage and its outline.
//!
//! Content: [`Skeleton::prepass`] decodes small cells in parallel, and a query decodes a visible
//! cell on demand, one at a time (see the `prepass` module). A decode records the cell's
//! placements, its own box, its record counts and its layers in the snapshot, and keeps its
//! shapes and texts in a [`PreviewCache`] held by the skeleton, charged against what the
//! snapshot leaves of `memory_budget`. A walk emits the shapes of every cell it enters that has
//! content.

mod prepass;
mod progress;

pub use prepass::{DECODE_BYTES_PER_SOURCE_BYTE, PrepassProgress};
pub use progress::{SCAN_SIDE, ScanCoverage};

use std::any::Any;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Range;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use rectilis_geom::{Point, Rect, Transform};
use rectilis_oasis::ReadOptions;

use crate::blocks::MAX_RECORD_FOOTPRINT;
use crate::error::IndexError;
use crate::map::Mapped;
use crate::model::{CancelFlag, CellId, Control, LayerKey, Placement, Rep, Shape, rep_bbox};
use crate::observe::{BuildObserver, ScannedCell, WrittenTiles};
use crate::query::{
    DENSITY_CELL_PX, Dens, Density, MAX_WALK_DEPTH, Offsets, PENDING_BYTES, Query, QueryEvent,
    QueryOptions, QuerySink, QueryStats, ResultForm, ShapeBatch, TextHit, area_of, batch_bytes,
    cell_region_of, count_offsets, transform_geometry,
};
use crate::sizing::QuerySizing;
use crate::source::{CellName, Source, StrictCell};
pub use crate::source::{ReadCounters, ReadCounts};

/// Cells (and their placements) per chunk of a snapshot.
pub const CHUNK: usize = 1_024;

/// Heap an empty `Arc<[T]>` holds: the two counts of its allocation, rounded up to what an
/// allocator hands out.
const EMPTY_ARC: u64 = 32;
/// What a cell costs besides its name, by what the snapshot holds for it:
/// - the `SkeletonCell` and the `Links` in their chunks;
/// - the two empty `Arc<[_]>` allocations of `Links` (placements and children);
/// - an entry of `by_name`, a `(String, CellId)` plus a control byte, doubled for the
///   hash table's load factor;
/// - a `CellId` in the list of top cells;
/// - a (reference number, `CellId`) of a strict file's cellname table.
const CELL_FIXED: u64 = (size_of::<SkeletonCell>()
    + size_of::<Links>()
    + 2 * EMPTY_ARC as usize
    + 2 * (size_of::<(String, CellId)>() + 1)
    + size_of::<CellId>()
    + size_of::<(u64, CellId)>()) as u64;
/// Bytes charged for a placement: the `Placed` in its `Arc<[_]>` and its entry in `children`.
const PLACEMENT_COST: u64 = (size_of::<Placed>() + size_of::<(CellId, u64)>()) as u64;
/// Bytes charged for each offset of an explicit repetition.
const OFFSET_COST: u64 = size_of::<Point>() as u64;
/// How many times the skeleton's budget the transient name tables of a strict open may take.
pub const TABLE_READ_FACTOR: u64 = 4;
/// The most cells a walk lists in `PreviewStats::deps`.
pub const MAX_DEPS: usize = 4_096;

/// What opening a skeleton may use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SkeletonOptions {
    /// Bytes the snapshot's cells, names and placements may take (see the module notes). Opening
    /// a strict file whose name tables need more is refused as `TablesOverBudget`.
    pub memory_budget: u64,
    /// Workers of the prepass that decodes small cells.
    pub threads: usize,
    /// The largest cell, in source bytes, the prepass decodes.
    pub cell_bytes: u64,
    /// The most source bytes the prepass decodes in all.
    pub total_bytes: u64,
    /// The largest cell, in source bytes, decoded on demand.
    pub on_demand_bytes: u64,
    /// The most memory an on-demand decode may take at its peak.
    pub on_demand_peak: u64,
}

impl Default for SkeletonOptions {
    fn default() -> SkeletonOptions {
        SkeletonOptions {
            memory_budget: 128 << 20,
            threads: std::thread::available_parallelism().map_or(1, usize::from),
            cell_bytes: 4 << 20,
            total_bytes: 256 << 20,
            on_demand_bytes: 64 << 20,
            on_demand_peak: 64 << 20,
        }
    }
}

/// How much a skeleton can learn of its file without the index.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SkeletonKind {
    /// Strict OASIS: names, offsets and boxes from the tables; cells can be read one at a time.
    Strict,
    /// GDSII: cells are found by the spans of one sequential scan.
    Gds,
    /// Non-strict OASIS, or either format gzip-wrapped: nothing but what a build's scan reports.
    Sequential,
}

/// Where a cell's box came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BoxSource {
    /// The file's `S_BOUNDING_BOX` property (or the builder's say-so).
    Property,
    /// Worked out from the cell's decoded content and its children's boxes.
    Decoded,
    /// Not known.
    None,
}

/// One cell of a snapshot.
#[derive(Clone, Debug, PartialEq)]
pub struct SkeletonCell {
    /// The cell's name.
    pub name: String,
    /// Its box, where one is known.
    pub bbox: Option<Rect>,
    /// Where that box came from, which says how much to trust it.
    pub bbox_from: BoxSource,
    /// The cell's content has been read.
    pub decoded: bool,
    /// Every placement of the cell is recorded (none was dropped for the budget).
    pub placements_complete: bool,
    /// The name is referred to but the file does not define the cell.
    pub ghost: bool,
    /// Where the cell's bytes are in the file, when known: its offset to the next cell's (or,
    /// for the last, to the first table or the end of the file).
    pub source_range: Option<Range<u64>>,
}

/// A placement of a child in a cell.
#[derive(Clone, Debug, PartialEq)]
struct Placed {
    child: CellId,
    placement: Placement,
    rep: Option<Rep>,
}

fn placed_cost(p: &Placed) -> u64 {
    placement_cost()
        + match &p.rep {
            Some(Rep::Explicit(offsets)) => OFFSET_COST.saturating_mul(offsets.len() as u64),
            _ => 0,
        }
}

/// What a cell named `name` is charged: `CELL_FIXED` and the name counted for each place it is
/// held (the cell and the key of `by_name`), rounded up to 8.
pub fn cell_cost(name: &str) -> u64 {
    (CELL_FIXED + 2 * name.len() as u64).next_multiple_of(8)
}

/// What a placement without an explicit repetition is charged; each offset of an explicit one
/// adds `size_of::<Point>()`.
pub fn placement_cost() -> u64 {
    PLACEMENT_COST.next_multiple_of(8)
}

/// What a snapshot keeps for a cell besides the cell itself.
#[derive(Clone, Debug)]
struct Links {
    /// Moves on any change to the cell's content.
    version: u32,
    /// Moves when a decode lands: the key of the cell's shapes in a [`PreviewCache`] (a change of
    /// the cell's box moves `version` and leaves its shapes where they are).
    content: u32,
    /// The shape and text records of the last decode.
    records: u32,
    /// The box of the cell's own shapes, when a decode found them.
    own: Option<Rect>,
    placed: Arc<[Placed]>,
    /// The distinct children with the copies placed of each, by child.
    children: Arc<[(CellId, u64)]>,
    /// The coverage of the cell's shapes gathered by the build's scan, while the cell was read.
    scan: Option<Arc<progress::ScanEntry>>,
    /// The cell's tiles, written by the build and not yet part of an index.
    written: Option<Arc<progress::WrittenCell>>,
}

impl Links {
    /// What `SkeletonSnapshot::version` reports: it moves when the cell's placements or box move
    /// and when its shapes are put back in the cache.
    fn stamp(&self) -> u32 {
        self.version.wrapping_add(self.content)
    }

    fn with_placed(version: u32, own: Option<Rect>, placed: Vec<Placed>) -> Links {
        let mut counts: Vec<(CellId, u64)> = placed
            .iter()
            .map(|p| (p.child, p.rep.as_ref().map_or(1, Rep::count)))
            .collect();
        counts.sort_by_key(|&(c, _)| c);
        let mut children: Vec<(CellId, u64)> = Vec::with_capacity(counts.len());
        for (c, n) in counts {
            match children.last_mut() {
                Some((last, total)) if *last == c => *total = total.saturating_add(n),
                _ => children.push((c, n)),
            }
        }
        Links {
            version,
            content: 0,
            records: 0,
            own,
            placed: Arc::from(placed),
            children: Arc::from(children),
            scan: None,
            written: None,
        }
    }
}

static NEXT_IDENTITY: AtomicU64 = AtomicU64::new(1);

/// What a skeleton knows at one moment. Immutable; see the module notes for how it is shared.
#[derive(Debug)]
pub struct SkeletonSnapshot {
    identity: u64,
    meters_per_dbu: f64,
    count: usize,
    cells: Vec<Arc<[SkeletonCell]>>,
    links: Vec<Arc<[Links]>>,
    by_name: Arc<HashMap<String, CellId>>,
    layers: Arc<[LayerKey]>,
    decoded: usize,
    truncated: bool,
    used: u64,
    budget: u64,
    /// The most a decode on demand may take at its peak (see `SkeletonOptions`).
    on_demand_peak: u64,
    /// The most a decoded cell has been charged.
    largest_decoded: u64,
    /// What the scan coverage and written tiles of the cells take, a part of `used`.
    progressive_bytes: u64,
    tops: OnceLock<Vec<CellId>>,
}

impl SkeletonSnapshot {
    fn fork(&self) -> SkeletonSnapshot {
        SkeletonSnapshot {
            identity: self.identity,
            meters_per_dbu: self.meters_per_dbu,
            count: self.count,
            cells: self.cells.clone(),
            links: self.links.clone(),
            by_name: self.by_name.clone(),
            layers: self.layers.clone(),
            decoded: self.decoded,
            truncated: self.truncated,
            used: self.used,
            budget: self.budget,
            on_demand_peak: self.on_demand_peak,
            largest_decoded: self.largest_decoded,
            progressive_bytes: self.progressive_bytes,
            tops: OnceLock::new(),
        }
    }

    /// Which skeleton this is a snapshot of: the same across its snapshots, different from every
    /// other skeleton's. With a cell and its [`version`](Self::version) it keys a
    /// [`PreviewCache`].
    pub fn identity(&self) -> u64 {
        self.identity
    }

    /// Metres per database unit: the physical size of one coordinate step.
    pub fn meters_per_dbu(&self) -> f64 {
        self.meters_per_dbu
    }

    /// How many cells the snapshot holds.
    pub fn cell_count(&self) -> usize {
        self.count
    }

    /// One cell, or `None` for an id this snapshot does not have.
    pub fn cell(&self, id: CellId) -> Option<&SkeletonCell> {
        let i = id.0 as usize;
        self.cells.get(i / CHUNK)?.get(i % CHUNK)
    }

    /// A cell's id by name.
    pub fn cell_by_name(&self, name: &str) -> Option<CellId> {
        self.by_name.get(name).copied()
    }

    fn links(&self, id: CellId) -> Option<&Links> {
        let i = id.0 as usize;
        self.links.get(i / CHUNK)?.get(i % CHUNK)
    }

    /// The distinct cells `id` places, in order of cell, with the copies of each (a repetition
    /// counts all its copies). Empty for a cell that is not decoded or unknown.
    pub fn children(&self, id: CellId) -> &[(CellId, u64)] {
        self.links(id).map_or(&[], |l| &l.children)
    }

    /// The cells nothing known places, the biggest box first and then by name. Before cells are
    /// decoded no placements are known, so this lists every cell.
    pub fn top_cells(&self) -> &[CellId] {
        self.tops.get_or_init(|| {
            let mut placed = vec![false; self.count];
            for chunk in &self.links {
                for l in chunk.iter() {
                    for &(c, _) in l.children.iter() {
                        if let Some(p) = placed.get_mut(c.0 as usize) {
                            *p = true;
                        }
                    }
                }
            }
            let mut tops: Vec<(u128, &str, CellId)> = (0..self.count)
                .filter(|&i| !placed[i])
                .filter_map(|i| {
                    let id = CellId(i as u32);
                    let c = self.cell(id)?;
                    (!c.ghost).then(|| (c.bbox.map_or(0, |b| b.area()), c.name.as_str(), id))
                })
                .collect();
            tops.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(b.1)));
            tops.into_iter().map(|(_, _, id)| id).collect()
        })
    }

    /// The layers decoded cells use.
    pub fn layers(&self) -> &[LayerKey] {
        &self.layers
    }

    /// How many cells have been decoded.
    pub fn decoded(&self) -> usize {
        self.decoded
    }

    /// Every cell the file defines is decoded with all its placements recorded.
    pub fn complete(&self) -> bool {
        !self.truncated
            && self
                .cells
                .iter()
                .all(|c| c.iter().all(|c| c.ghost || c.placements_complete))
    }

    /// A placement was dropped for the budget.
    pub fn truncated(&self) -> bool {
        self.truncated
    }

    /// Moves on any change to the cell's content (its box, its placements, its being decoded). 0
    /// for a cell the snapshot does not have.
    pub fn version(&self, id: CellId) -> u32 {
        self.links(id).map_or(0, Links::stamp)
    }

    /// Whether every `(cell, version)` of `deps` (as a walk lists them in
    /// [`PreviewStats::deps`]) is still current: an answer built from them would be the same.
    pub fn unchanged(&self, deps: &[(CellId, u32)]) -> bool {
        deps.iter()
            .all(|&(id, v)| self.links(id).is_some_and(|l| l.stamp() == v))
    }

    /// Moves when a decode of the cell lands. 0 for a cell the snapshot does not have.
    pub fn content_version(&self, id: CellId) -> u32 {
        self.links(id).map_or(0, |l| l.content)
    }

    /// The shape and text records the last decode of the cell found.
    pub fn records(&self, id: CellId) -> u32 {
        self.links(id).map_or(0, |l| l.records)
    }

    /// The most memory the decode of any one cell took (its real size, as charged).
    pub fn largest_decoded(&self) -> u64 {
        self.largest_decoded
    }

    /// The options of a preview query under `budget` and what it takes: the counterpart of
    /// [`QueryOptions::sized`] for a snapshot, which needs no index. The level of detail is on.
    /// The decoded cell cache and the cell raster cache of a query are sized from the budget as
    /// for an index; a query holds the polygons waiting for the next event, the largest cell a
    /// decode has recorded (a walk holds one at a time) and a written tile part's footprint.
    /// `exclusive_bytes` is the peak of the one decode on demand that may run beside the queries.
    pub fn sizing(&self, budget: u64) -> QuerySizing {
        let mut options = QueryOptions::with_lod();
        crate::sizing::cap_caches(&mut options, budget);
        QuerySizing {
            options,
            per_query_bytes: PENDING_BYTES
                .saturating_add(self.largest_decoded)
                .saturating_add(MAX_RECORD_FOOTPRINT),
            polygon_bytes: self.largest_decoded,
            cache_bytes: options.cell_cache_bytes + options.raster_cache_bytes,
            exclusive_bytes: self.on_demand_peak,
        }
    }

    /// What the snapshot's cells, names and placements are charged at.
    pub fn used_bytes(&self) -> u64 {
        self.used
    }

    /// The chunks of cells, for tests of sharing.
    #[doc(hidden)]
    pub fn cell_chunks(&self) -> &[Arc<[SkeletonCell]>] {
        &self.cells
    }

    /// How many chunks of placements this snapshot shares with `other`, by position.
    #[doc(hidden)]
    pub fn shared_link_chunks(&self, other: &SkeletonSnapshot) -> usize {
        self.links
            .iter()
            .zip(&other.links)
            .filter(|(a, b)| Arc::ptr_eq(a, b))
            .count()
    }

    fn view(&self, i: usize) -> View<'_> {
        match (self.cell(CellId(i as u32)), self.links(CellId(i as u32))) {
            (Some(c), Some(l)) => View {
                bbox: c.bbox,
                from: c.bbox_from,
                decoded: c.decoded,
                complete: c.placements_complete,
                ghost: c.ghost,
                own: l.own,
                placed: &l.placed,
            },
            _ => View::NONE,
        }
    }
}

// ---------------------------------------------------------------------------------------
// Boxes, bottom-up.
// ---------------------------------------------------------------------------------------

/// What `compute_boxes` reads of a cell.
struct View<'a> {
    bbox: Option<Rect>,
    from: BoxSource,
    decoded: bool,
    complete: bool,
    ghost: bool,
    own: Option<Rect>,
    placed: &'a [Placed],
}

impl View<'_> {
    const NONE: View<'static> = View {
        bbox: None,
        from: BoxSource::None,
        decoded: false,
        complete: false,
        ghost: false,
        own: None,
        placed: &[],
    };

    /// A box worked out from content: the cell is decoded in full and has no box of the file's.
    fn computed(&self) -> bool {
        self.decoded && self.complete && !self.ghost && self.from != BoxSource::Property
    }
}

/// What the box of a cell comes to.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Extent {
    Known(Rect),
    /// Decoded, with nothing in it.
    Empty,
    /// Not known: something below is not decoded, or the cell is in a cycle.
    Unknown,
}

/// The boxes of every cell that has none of the file's but is decoded in full: its own shapes'
/// box and its children's, placed. A child whose box is not known makes the parent's unknown, as
/// does a cycle. Iterative, so a hierarchy of any depth fits any stack. The result has an entry
/// for each such cell.
fn compute_boxes<'a>(n: usize, view: &dyn Fn(usize) -> View<'a>) -> HashMap<u32, Extent> {
    let mut done: HashMap<u32, Extent> = HashMap::new();
    let mut open: HashSet<u32> = HashSet::new();
    // A frame is a cell and the next of its placements to look at, with whether a child it has
    // met was unresolved (still being worked out above it in the stack: a cycle).
    let mut stack: Vec<(u32, usize, bool)> = Vec::new();
    for start in 0..n {
        let start = start as u32;
        if !view(start as usize).computed() || done.contains_key(&start) {
            continue;
        }
        open.insert(start);
        stack.push((start, 0, false));
        while let Some(&(c, i, cyclic)) = stack.last() {
            let v = view(c as usize);
            if let Some(p) = v.placed.get(i) {
                let child = p.child.0;
                let mut cyclic = cyclic;
                let mut descend = false;
                if open.contains(&child) {
                    cyclic = true;
                } else if (child as usize) < n
                    && view(child as usize).computed()
                    && !done.contains_key(&child)
                {
                    descend = true;
                }
                if let Some(top) = stack.last_mut() {
                    *top = (c, i + 1, cyclic);
                }
                if descend {
                    open.insert(child);
                    stack.push((child, 0, false));
                }
                continue;
            }
            // Every placement has been looked at; the children that could be worked out are in
            // `done`.
            let extent = if cyclic {
                Extent::Unknown
            } else {
                extent_of(&v, &|id| {
                    let cv = view(id as usize);
                    if cv.computed() {
                        done.get(&id).copied().unwrap_or(Extent::Unknown)
                    } else if cv.decoded && cv.complete && cv.from != BoxSource::Property {
                        Extent::Unknown
                    } else {
                        match cv.bbox {
                            Some(b) => Extent::Known(b),
                            None => Extent::Unknown,
                        }
                    }
                })
            };
            done.insert(c, extent);
            open.remove(&c);
            stack.pop();
        }
    }
    done
}

fn extent_of(v: &View<'_>, child: &dyn Fn(u32) -> Extent) -> Extent {
    let mut out = v.own;
    for p in v.placed {
        let b = match child(p.child.0) {
            Extent::Known(b) => b,
            Extent::Empty => continue,
            Extent::Unknown => return Extent::Unknown,
        };
        let base = p.placement.transform(Point::new(0, 0)).apply_rect(&b);
        let Some(placed) = base.and_then(|b| rep_bbox(&b, p.rep.as_ref())) else {
            return Extent::Unknown;
        };
        out = Some(out.map_or(placed, |o| o.union(&placed)));
    }
    out.map_or(Extent::Empty, Extent::Known)
}

fn apply_extent(cell: &mut SkeletonCell, e: Extent) {
    match e {
        Extent::Known(b) => {
            cell.bbox = Some(b);
            cell.bbox_from = BoxSource::Decoded;
        }
        Extent::Empty | Extent::Unknown => {
            cell.bbox = None;
            cell.bbox_from = BoxSource::None;
        }
    }
}

// ---------------------------------------------------------------------------------------
// Building and editing.
// ---------------------------------------------------------------------------------------

fn chunked<T>(items: Vec<T>) -> Vec<Arc<[T]>> {
    let mut out = Vec::with_capacity(items.len().div_ceil(CHUNK));
    let mut it = items.into_iter();
    loop {
        let chunk: Vec<T> = it.by_ref().take(CHUNK).collect();
        if chunk.is_empty() {
            return out;
        }
        out.push(Arc::from(chunk));
    }
}

/// Makes a [`SkeletonSnapshot`] without a file: for tests, and for what reads a file's tables.
/// Cells are added with [`cell`](Self::cell), placements with [`place`](Self::place), and a cell
/// whose content is all in is marked with [`decoded`](Self::decoded).
pub struct SkeletonBuilder {
    meters_per_dbu: f64,
    budget: u64,
    cells: Vec<SkeletonCell>,
    own: Vec<Option<Rect>>,
    placed: Vec<Vec<Placed>>,
    by_name: HashMap<String, CellId>,
    layers: Vec<LayerKey>,
    /// Cells that had a placement dropped.
    dropped: HashSet<u32>,
    used: u64,
    truncated: bool,
    identity: u64,
    on_demand_peak: u64,
}

impl SkeletonBuilder {
    /// A builder with no limit on memory.
    pub fn new(meters_per_dbu: f64) -> SkeletonBuilder {
        SkeletonBuilder::with_budget(meters_per_dbu, u64::MAX)
    }

    /// A builder that drops placements past `budget` bytes (see the module notes).
    pub fn with_budget(meters_per_dbu: f64, budget: u64) -> SkeletonBuilder {
        SkeletonBuilder {
            meters_per_dbu,
            budget,
            cells: Vec::new(),
            own: Vec::new(),
            placed: Vec::new(),
            by_name: HashMap::new(),
            layers: Vec::new(),
            dropped: HashSet::new(),
            used: 0,
            truncated: false,
            identity: NEXT_IDENTITY.fetch_add(1, Ordering::Relaxed),
            on_demand_peak: 0,
        }
    }

    /// Records the most a decode on demand may take at its peak, for
    /// [`SkeletonSnapshot::sizing`].
    pub fn on_demand_peak(mut self, bytes: u64) -> SkeletonBuilder {
        self.on_demand_peak = bytes;
        self
    }

    /// Makes the snapshot another one of the skeleton `identity` belongs to.
    pub(crate) fn with_identity(mut self, identity: u64) -> SkeletonBuilder {
        self.identity = identity;
        self
    }

    /// Adds a cell with `bbox` as the file's own word for its box, or returns the cell of that
    /// name if there is one already (the first definition stands).
    pub fn cell(&mut self, name: &str, bbox: Option<Rect>) -> CellId {
        self.define(name, bbox, None, false)
    }

    pub(crate) fn define(
        &mut self,
        name: &str,
        bbox: Option<Rect>,
        source_range: Option<Range<u64>>,
        ghost: bool,
    ) -> CellId {
        if let Some(&id) = self.by_name.get(name) {
            return id;
        }
        let Ok(index) = u32::try_from(self.cells.len()) else {
            return CellId(u32::MAX);
        };
        if index == u32::MAX {
            return CellId(u32::MAX);
        }
        let id = CellId(index);
        self.by_name.insert(name.to_string(), id);
        self.used = self.used.saturating_add(cell_cost(name));
        self.cells.push(SkeletonCell {
            name: name.to_string(),
            bbox,
            bbox_from: if bbox.is_some() {
                BoxSource::Property
            } else {
                BoxSource::None
            },
            decoded: false,
            placements_complete: false,
            ghost,
            source_range,
        });
        self.own.push(None);
        self.placed.push(Vec::new());
        id
    }

    /// Records that `parent` places `child`, once or with `rep`. Past the budget the placement is
    /// dropped: the snapshot is `truncated()` and the cell's placements are not complete.
    pub fn place(&mut self, parent: CellId, child: CellId, placement: Placement, rep: Option<Rep>) {
        let p = Placed {
            child,
            placement,
            rep,
        };
        let cost = placed_cost(&p);
        let n = self.cells.len();
        if parent.0 as usize >= n || child.0 as usize >= n {
            return;
        }
        if self.used.saturating_add(cost) > self.budget {
            self.truncated = true;
            self.dropped.insert(parent.0);
            return;
        }
        self.used += cost;
        if let Some(list) = self.placed.get_mut(parent.0 as usize) {
            list.push(p);
        }
    }

    /// Marks the cell's content as read: the placements recorded are all it has, unless one was
    /// dropped for the budget.
    pub fn decoded(&mut self, cell: CellId) {
        if let Some(c) = self.cells.get_mut(cell.0 as usize) {
            c.decoded = true;
        }
    }

    /// The box of the cell's own shapes, which a decode finds.
    pub fn own_bbox(&mut self, cell: CellId, bbox: Rect) {
        if let Some(o) = self.own.get_mut(cell.0 as usize) {
            *o = Some(bbox);
        }
    }

    /// Notes a layer a decoded cell uses.
    pub fn layer(&mut self, key: LayerKey) {
        if let Err(at) = self.layers.binary_search(&key) {
            self.layers.insert(at, key);
        }
    }

    /// The snapshot, as the cells and layers pushed so far describe it.
    pub fn build(mut self) -> SkeletonSnapshot {
        let n = self.cells.len();
        for (i, c) in self.cells.iter_mut().enumerate() {
            let dropped = self.dropped.contains(&(i as u32));
            c.placements_complete = c.decoded && !dropped;
            if c.ghost {
                c.decoded = false;
                c.placements_complete = false;
            }
        }
        let placed = std::mem::take(&mut self.placed);
        let links: Vec<Links> = placed
            .into_iter()
            .zip(&self.own)
            .map(|(p, own)| Links::with_placed(0, *own, p))
            .collect();
        let computed = {
            let cells = &self.cells;
            let links = &links;
            compute_boxes(n, &|i| match (cells.get(i), links.get(i)) {
                (Some(c), Some(l)) => View {
                    bbox: c.bbox,
                    from: c.bbox_from,
                    decoded: c.decoded,
                    complete: c.placements_complete,
                    ghost: c.ghost,
                    own: l.own,
                    placed: &l.placed,
                },
                _ => View::NONE,
            })
        };
        for (id, e) in computed {
            if let Some(c) = self.cells.get_mut(id as usize) {
                apply_extent(c, e);
            }
        }
        let decoded = self.cells.iter().filter(|c| c.decoded).count();
        SkeletonSnapshot {
            identity: self.identity,
            meters_per_dbu: self.meters_per_dbu,
            count: n,
            cells: chunked(self.cells),
            links: chunked(links),
            by_name: Arc::new(self.by_name),
            layers: Arc::from(self.layers),
            decoded,
            truncated: self.truncated,
            used: self.used,
            budget: self.budget,
            on_demand_peak: self.on_demand_peak,
            largest_decoded: 0,
            progressive_bytes: 0,
            tops: OnceLock::new(),
        }
    }
}

/// Changes to a snapshot, copying only the chunks it touches. Made by
/// [`Skeleton::edit`] (or [`SkeletonSnapshot::edit`]); [`finish`](Self::finish) works out the
/// boxes that depend on what changed and gives the new snapshot.
pub struct SkeletonEdit {
    snap: SkeletonSnapshot,
    owned_cells: HashSet<usize>,
    owned_links: HashSet<usize>,
    /// Bytes of chunks copied by this edit, charged to the budget while it runs.
    copied: u64,
    /// Something changed, so there is a new snapshot.
    dirty: bool,
    /// Something changed that the boxes of cells depend on (their content or their children), so
    /// `finish` works the boxes out again. A change of a cell's version alone does not.
    stale: bool,
}

impl SkeletonSnapshot {
    /// Starts an edit of a copy of this snapshot, which is not altered.
    pub fn edit(&self) -> SkeletonEdit {
        SkeletonEdit {
            snap: self.fork(),
            owned_cells: HashSet::new(),
            owned_links: HashSet::new(),
            copied: 0,
            dirty: false,
            stale: false,
        }
    }
}

impl SkeletonEdit {
    fn cell_mut(&mut self, id: CellId) -> Option<&mut SkeletonCell> {
        let i = id.0 as usize;
        let chunk = self.snap.cells.get_mut(i / CHUNK)?;
        if self.owned_cells.insert(i / CHUNK) {
            self.copied = self
                .copied
                .saturating_add((chunk.len() * size_of::<SkeletonCell>()) as u64);
            *chunk = Arc::from(chunk.to_vec());
        }
        Arc::get_mut(chunk)?.get_mut(i % CHUNK)
    }

    fn links_mut(&mut self, id: CellId) -> Option<&mut Links> {
        let i = id.0 as usize;
        let chunk = self.snap.links.get_mut(i / CHUNK)?;
        if self.owned_links.insert(i / CHUNK) {
            self.copied = self
                .copied
                .saturating_add((chunk.len() * size_of::<Links>()) as u64);
            *chunk = Arc::from(chunk.to_vec());
        }
        Arc::get_mut(chunk)?.get_mut(i % CHUNK)
    }

    fn bump(&mut self, id: CellId) {
        self.bump_version(id);
        self.stale = true;
    }

    /// Moves the cell's version without touching anything its box depends on.
    fn bump_version(&mut self, id: CellId) {
        if let Some(l) = self.links_mut(id) {
            l.version = l.version.wrapping_add(1);
        }
        self.dirty = true;
    }

    /// Replaces the placements of `cell` with those a decode found, and marks the cell decoded.
    /// Placements past the budget are dropped, which leaves the cell's placements incomplete and
    /// the snapshot truncated.
    pub fn set_placements(
        &mut self,
        cell: CellId,
        placements: Vec<(CellId, Placement, Option<Rep>)>,
    ) {
        let n = self.snap.count;
        if cell.0 as usize >= n {
            return;
        }
        let old: u64 = self
            .snap
            .links(cell)
            .map_or(0, |l| l.placed.iter().map(placed_cost).sum());
        let mut used = self.snap.used.saturating_sub(old);
        let mut kept = Vec::with_capacity(placements.len());
        let mut dropped = false;
        // The chunks this edit copies are charged before anything else is added.
        let _ = (
            self.cell_mut(cell).is_some(),
            self.links_mut(cell).is_some(),
        );
        for (child, placement, rep) in placements {
            let p = Placed {
                child,
                placement,
                rep,
            };
            let cost = placed_cost(&p);
            if child.0 as usize >= n
                || used.saturating_add(cost).saturating_add(self.copied) > self.snap.budget
            {
                dropped |= (child.0 as usize) < n;
                continue;
            }
            used += cost;
            kept.push(p);
        }
        self.snap.used = used;
        self.snap.truncated |= dropped;
        let (own, version) = self
            .snap
            .links(cell)
            .map_or((None, 0), |l| (l.own, l.version));
        if let Some(l) = self.links_mut(cell) {
            let (scan, written) = (l.scan.take(), l.written.take());
            *l = Links::with_placed(version, own, kept);
            l.scan = scan;
            l.written = written;
        }
        let newly = match self.cell_mut(cell) {
            Some(c) => {
                let newly = !c.decoded;
                c.decoded = true;
                c.placements_complete = !dropped;
                newly
            }
            None => false,
        };
        if newly {
            self.snap.decoded += 1;
        }
        self.bump(cell);
    }

    /// Records a decode that landed: the placements (as `set_placements`), the box of the cell's
    /// own shapes, its record count, the layers it uses and what it was charged. Moves the
    /// cell's content version, which keys its shapes in a [`PreviewCache`]; returns the new one.
    fn set_decoded(
        &mut self,
        cell: CellId,
        placements: Vec<(CellId, Placement, Option<Rep>)>,
        found: &prepass::Found,
    ) -> u32 {
        self.set_placements(cell, placements);
        let mut content = 0;
        if let Some(l) = self.links_mut(cell) {
            l.own = found.own;
            l.records = found.records;
            l.content = l.content.wrapping_add(1);
            content = l.content;
        }
        self.snap.largest_decoded = self.snap.largest_decoded.max(found.bytes);
        self.add_layers(&found.layers);
        content
    }

    /// Records that the shapes of a cell already decoded are back in the cache: only the content
    /// version moves (and with it `SkeletonSnapshot::version`, so an answer drawn without them is
    /// built again); the placements and the box are as they were. Returns the new content
    /// version.
    fn bump_content(&mut self, cell: CellId, bytes: u64) -> u32 {
        let mut content = 0;
        if let Some(l) = self.links_mut(cell) {
            l.content = l.content.wrapping_add(1);
            content = l.content;
        }
        self.snap.largest_decoded = self.snap.largest_decoded.max(bytes);
        self.dirty = true;
        content
    }

    /// Sets the box of the cell's own shapes.
    pub fn set_own_bbox(&mut self, cell: CellId, bbox: Option<Rect>) {
        if let Some(l) = self.links_mut(cell) {
            l.own = bbox;
            self.bump(cell);
        }
    }

    /// Notes layers used by decoded cells.
    pub fn add_layers(&mut self, keys: &[LayerKey]) {
        let mut merged: Vec<LayerKey> = self.snap.layers.to_vec();
        for &k in keys {
            if let Err(at) = merged.binary_search(&k) {
                merged.insert(at, k);
            }
        }
        if merged.len() != self.snap.layers.len() {
            self.snap.layers = Arc::from(merged);
            self.dirty = true;
        }
    }

    /// Works out the boxes of cells that have none of the file's, bumps the version of each cell
    /// whose box changed, and gives the new snapshot.
    pub fn finish(mut self) -> SkeletonSnapshot {
        if self.stale {
            let computed = compute_boxes(self.snap.count, &|i| self.snap.view(i));
            let mut changes: Vec<(u32, Extent)> = computed.into_iter().collect();
            changes.sort_by_key(|&(id, _)| id);
            for (id, e) in changes {
                let id = CellId(id);
                let differs = self.snap.cell(id).is_some_and(|c| {
                    let mut probe = c.clone();
                    apply_extent(&mut probe, e);
                    probe.bbox != c.bbox || probe.bbox_from != c.bbox_from
                });
                if differs {
                    if let Some(c) = self.cell_mut(id) {
                        apply_extent(c, e);
                    }
                    self.bump(id);
                }
            }
        }
        self.snap
    }

    /// Adds the cells `wanted` (a name, and whether the file defines it as opposed to only placing
    /// it) that the snapshot lacks, in one go: appending a cell at a time would copy its last
    /// chunk each time. A name the snapshot has is returned as it is, and a ghost the file now
    /// defines stops being one. A cell that would pass the budget is not added (`None`) and the
    /// snapshot is `truncated()`; names are the one thing the strict open refuses a budget for,
    /// but a build's scan cannot refuse.
    fn define_many(&mut self, wanted: &[(String, bool)]) -> Vec<Option<CellId>> {
        let mut ids = Vec::with_capacity(wanted.len());
        let mut fresh: Vec<SkeletonCell> = Vec::new();
        let mut unghost: Vec<CellId> = Vec::new();
        let base = self.snap.count;
        {
            let by_name = Arc::make_mut(&mut self.snap.by_name);
            for (name, defined) in wanted {
                if let Some(&id) = by_name.get(name) {
                    if *defined {
                        unghost.push(id);
                    }
                    ids.push(Some(id));
                    continue;
                }
                let cost = cell_cost(name);
                let index = base + fresh.len();
                if index >= u32::MAX as usize
                    || self
                        .snap
                        .used
                        .saturating_add(cost)
                        .saturating_add(self.copied)
                        > self.snap.budget
                {
                    self.snap.truncated = true;
                    ids.push(None);
                    continue;
                }
                let id = CellId(index as u32);
                by_name.insert(name.clone(), id);
                self.snap.used += cost;
                fresh.push(SkeletonCell {
                    name: name.clone(),
                    bbox: None,
                    bbox_from: BoxSource::None,
                    decoded: false,
                    placements_complete: false,
                    ghost: !*defined,
                    source_range: None,
                });
                ids.push(Some(id));
            }
        }
        if !fresh.is_empty() {
            self.dirty = true;
            self.stale = true;
            self.snap.count += fresh.len();
            let links: Vec<Links> = fresh
                .iter()
                .map(|_| Links::with_placed(0, None, Vec::new()))
                .collect();
            // The last chunk is rebuilt with the new cells after it; every chunk made here is
            // this edit's own.
            let mut cells: Vec<SkeletonCell> = Vec::new();
            if self.snap.cells.last().is_some_and(|c| c.len() < CHUNK)
                && let Some(last) = self.snap.cells.pop()
            {
                self.owned_cells.remove(&self.snap.cells.len());
                self.copied = self
                    .copied
                    .saturating_add((last.len() * size_of::<SkeletonCell>()) as u64);
                cells = last.to_vec();
            }
            let first_chunk = self.snap.cells.len();
            cells.extend(fresh);
            self.snap.cells.extend(chunked(cells));
            self.owned_cells.extend(first_chunk..self.snap.cells.len());
            let mut all: Vec<Links> = Vec::new();
            if self.snap.links.len() > first_chunk
                && let Some(last) = self.snap.links.pop()
            {
                self.owned_links.remove(&self.snap.links.len());
                self.copied = self
                    .copied
                    .saturating_add((last.len() * size_of::<Links>()) as u64);
                all = last.to_vec();
            }
            let first_links = self.snap.links.len();
            all.extend(links);
            self.snap.links.extend(chunked(all));
            self.owned_links.extend(first_links..self.snap.links.len());
        }
        for id in unghost {
            if self.snap.cell(id).is_some_and(|c| c.ghost)
                && let Some(c) = self.cell_mut(id)
            {
                c.ghost = false;
                self.bump(id);
            }
        }
        ids
    }

    /// Gives the cell called `from` the name `to`, unless a cell has that name already.
    fn rename(&mut self, from: &str, to: &str) -> bool {
        if from == to || self.snap.by_name.contains_key(to) {
            return false;
        }
        let Some(&id) = self.snap.by_name.get(from) else {
            return false;
        };
        let by_name = Arc::make_mut(&mut self.snap.by_name);
        by_name.remove(from);
        by_name.insert(to.to_string(), id);
        self.snap.used = self
            .snap
            .used
            .saturating_add(cell_cost(to))
            .saturating_sub(cell_cost(from));
        if let Some(c) = self.cell_mut(id) {
            c.name = to.to_string();
        }
        self.bump(id);
        true
    }

    /// Puts the cells a build's scan found in the snapshot (see `impl BuildObserver for
    /// Skeleton`). A cell that is decoded already keeps what it has.
    fn apply_observed(&mut self, cells: Vec<ObservedCell>) {
        let mut wanted: Vec<(String, bool)> = Vec::new();
        for c in &cells {
            wanted.push((c.name.clone(), true));
            wanted.extend(c.placements.iter().map(|p| (p.0.clone(), false)));
        }
        let ids = self.define_many(&wanted);
        let mut at = 0;
        for c in cells {
            let me = ids.get(at).copied().flatten();
            let kids = &ids[at + 1..at + 1 + c.placements.len()];
            at += 1 + c.placements.len();
            let Some(me) = me else { continue };
            if self.snap.cell(me).is_none_or(|k| k.decoded) {
                continue;
            }
            let placements: Vec<(CellId, Placement, Option<Rep>)> = c
                .placements
                .into_iter()
                .zip(kids)
                .filter_map(|((_, p, rep), kid)| kid.map(|k| (k, p, rep)))
                .collect();
            let found = prepass::Found {
                own: c.own,
                records: c.records,
                bytes: 0,
                layers: c.layers,
            };
            self.set_decoded(me, placements, &found);
            if c.truncated
                && let Some(k) = self.cell_mut(me)
            {
                k.placements_complete = false;
                // The box of the shapes seen while the cell was scanned is not the cell's box.
                if k.bbox_from == BoxSource::Decoded {
                    k.bbox = None;
                    k.bbox_from = BoxSource::None;
                }
            }
        }
    }

    /// Whether anything was changed.
    pub fn is_dirty(&self) -> bool {
        self.dirty
    }
}

// ---------------------------------------------------------------------------------------
// The skeleton of a file.
// ---------------------------------------------------------------------------------------

/// A layout opened for preview. See the module notes. It is `Send + Sync`: a snapshot is taken
/// with [`snapshot`](Self::snapshot) and queried without the skeleton.
pub struct Skeleton {
    inner: Arc<Inner>,
}

/// What a skeleton is: shared with the workers that decode for it, so they can outlive a call.
struct Inner {
    mapped: Mapped,
    kind: SkeletonKind,
    read: ReadOptions,
    counters: Arc<ReadCounters>,
    opts: SkeletonOptions,
    state: Mutex<Arc<SkeletonSnapshot>>,
    generation: AtomicU64,
    /// A strict file's cellname reference numbers, by number.
    numbers: Vec<(u64, CellId)>,
    /// The shapes and texts of decoded cells, by (skeleton, cell, content version).
    cache: PreviewCache,
    decode: prepass::DecodeState,
    /// Cells a build has reported and the snapshot does not hold yet.
    observed: Mutex<Observed>,
    /// Coverage gathered by a build's scan, and the section files written tiles are read from.
    progress: progress::Progress,
}

/// A cell a build's scan found, waiting to be put in the snapshot.
struct ObservedCell {
    name: String,
    own: Option<Rect>,
    /// Shape records, at least 1 for a cell with anything of its own so that it is drawn.
    records: u32,
    layers: Vec<LayerKey>,
    /// Child names (`#n` for a number) with where and how often.
    placements: Vec<(String, Placement, Option<Rep>)>,
    truncated: bool,
}

#[derive(Default)]
struct Observed {
    cells: Vec<ObservedCell>,
    bytes: u64,
    last_flush: Option<Instant>,
    last_cost: Duration,
    /// Coverage and written tiles waiting to be put in the snapshot with the cells.
    batch: progress::Batch,
}

/// Cells found by a build are put in the snapshot no more than this often, however fast they
/// come, and at most one flush in four of the time spent flushing, because a flush works over
/// every cell (see [`Skeleton::edit`]).
const OBSERVED_FLUSH_EVERY: Duration = Duration::from_millis(100);
/// Cells found by a build are flushed whatever the time once they hold this many bytes.
const OBSERVED_FLUSH_BYTES: u64 = 16 << 20;

impl Skeleton {
    /// Maps `source` and reads what its kind allows (see the module notes). Reads no cell.
    pub fn open(source: &Path, opts: &SkeletonOptions) -> Result<Skeleton, IndexError> {
        let mapped = Mapped::open(source)?;
        let read = crate::build::IndexOptions::default().read;
        let counters = Arc::new(ReadCounters::default());
        let (kind, snapshot, numbers) = {
            // The name tables are read within a bound set by the skeleton's own budget, with no
            // allowance per input byte, so a file with more names than the share allows stops
            // the read, not the process. The reader charges each cellname with its two
            // properties at about 600 bytes while the snapshot keeps about 250, and frees the
            // tables on return, so the read may take `TABLE_READ_FACTOR` times the budget; the
            // exact charge of the snapshot is checked after.
            let bounded = ReadOptions {
                max_model_bytes: opts.memory_budget.saturating_mul(TABLE_READ_FACTOR),
                model_bytes_per_input_byte: 0,
                ..read
            };
            let src = Source::open_counted(mapped.bytes(), &bounded, counters.clone())?;
            open_snapshot(&src, mapped.bytes(), opts).map_err(|e| match e {
                IndexError::Oasis(rectilis_oasis::OasisError::ModelTooLarge { limit, .. }) => {
                    IndexError::TablesOverBudget {
                        what: "skeleton name tables",
                        more_than: true,
                        need: limit,
                        limit,
                        budget: opts.memory_budget,
                        suggested: opts.memory_budget.saturating_mul(TABLE_READ_FACTOR),
                    }
                }
                other => other,
            })?
        };
        let cache = PreviewCache::new(opts.memory_budget.saturating_sub(snapshot.used_bytes()));
        Ok(Skeleton {
            inner: Arc::new(Inner {
                mapped,
                kind,
                read,
                counters,
                opts: *opts,
                state: Mutex::new(Arc::new(snapshot)),
                generation: AtomicU64::new(0),
                numbers,
                cache,
                decode: prepass::DecodeState::default(),
                observed: Mutex::new(Observed::default()),
                progress: progress::Progress::default(),
            }),
        })
    }

    /// Which kind of skeleton this is: what it was built from.
    pub fn kind(&self) -> SkeletonKind {
        self.inner.kind
    }

    /// The options it was built with.
    pub fn options(&self) -> &SkeletonOptions {
        &self.inner.opts
    }

    /// What every `Source` this skeleton opened has read.
    pub fn read_counts(&self) -> ReadCounts {
        self.inner.counters.counts()
    }

    /// Counts the changes made with [`edit`](Self::edit) that changed something.
    pub fn generation(&self) -> u64 {
        self.inner.generation.load(Ordering::Acquire)
    }

    /// What the skeleton knows now.
    pub fn snapshot(&self) -> Arc<SkeletonSnapshot> {
        self.inner.snapshot()
    }

    /// Changes the skeleton's snapshot with `f`. Edits run one at a time, holding the state's
    /// lock, and each one's `finish` recomputes boxes over every cell and placement (O(cells +
    /// placements)): batch changes into one call. When `f` changed
    /// something, a new snapshot replaces the old one (which holders keep) and `generation`
    /// moves.
    pub fn edit(&self, f: impl FnOnce(&mut SkeletonEdit)) {
        self.inner.edit(f);
    }

    /// A `Source` over the skeleton's map, counting into the skeleton's counters. One per
    /// query, for the stages that read cells.
    #[doc(hidden)]
    pub fn source(&self) -> Result<Source<'_>, IndexError> {
        self.inner.source()
    }

    /// The shapes and texts of the cells decoded so far.
    pub fn cache(&self) -> &PreviewCache {
        &self.inner.cache
    }

    /// Answers `q` from the current snapshot as [`SkeletonSnapshot::query`] does, and also emits
    /// the shapes (and texts, when `q.texts` is set) of the decoded cells it enters, as a flat
    /// query of an index would, within `opts.cell_cache_bytes`-sized batches. A visible cell
    /// that has no content is asked for (see [`Skeleton::prepass`] and the `prepass` module notes): it is an
    /// outline in this answer, its version moves when the decode lands, and `deps` then fail
    /// [`SkeletonSnapshot::unchanged`].
    pub fn query(
        &self,
        q: &Query,
        opts: &QueryOptions,
        cancel: Option<&CancelFlag>,
        sink: &mut dyn QuerySink,
    ) -> Result<PreviewStats, IndexError> {
        let snap = self.snapshot();
        let ctx = PreviewContext {
            cache: None,
            cancel,
        };
        snap.query_through(q, opts, ctx, Some(&self.inner), sink)
    }

    /// [`query`](Self::query) over `snap`, a snapshot of this skeleton taken earlier, so that a
    /// client that keeps the snapshot it was handed gets the same answer for it however far the
    /// skeleton has moved. The decoded shapes are the skeleton's: a cell whose shapes the cache
    /// has dropped since is asked for again, as in a query of the current snapshot. `Unsupported`
    /// for a snapshot of another skeleton.
    pub fn query_snapshot(
        &self,
        snap: &SkeletonSnapshot,
        q: &Query,
        opts: &QueryOptions,
        cancel: Option<&CancelFlag>,
        sink: &mut dyn QuerySink,
    ) -> Result<PreviewStats, IndexError> {
        if snap.identity() != self.inner.snapshot().identity() {
            return Err(IndexError::Unsupported(
                "a snapshot of another skeleton".to_string(),
            ));
        }
        let ctx = PreviewContext {
            cache: None,
            cancel,
        };
        snap.query_through(q, opts, ctx, Some(&self.inner), sink)
    }
}

/// What a name the file gave a cell is called in a snapshot: a reference number shows as `#n`
/// until the cellname table says which name it stands for.
fn shown_name(name: &CellName) -> String {
    match name {
        CellName::Name(s) => s.clone(),
        CellName::Number(n) => format!("#{n}"),
    }
}

impl Skeleton {
    /// Puts everything the build has reported since the last flush in the snapshot, in one edit
    /// (an edit works over every cell: see [`Skeleton::edit`]).
    fn flush_observed(&self) {
        let (cells, batch) = {
            let mut o = self
                .inner
                .observed
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            o.bytes = 0;
            (std::mem::take(&mut o.cells), std::mem::take(&mut o.batch))
        };
        if cells.is_empty() && batch.is_empty() {
            return;
        }
        let started = Instant::now();
        let mut left = Vec::new();
        self.inner.edit(|e| {
            e.apply_observed(cells);
            left = e.apply_progress(batch, self.inner.progress.written_names());
        });
        self.inner.fit_cache();
        let mut o = self
            .inner
            .observed
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        // Coverage of cells the snapshot does not have yet waits for the next flush, unless a
        // newer one has come or the share it may take is spent.
        let cap = self.inner.opts.memory_budget / 4;
        let in_snapshot = self.inner.snapshot().progressive_bytes();
        let mut held: u64 = o.batch.coverage.values().map(|e| e.bytes()).sum();
        for (name, entry) in left {
            if !o.batch.coverage.contains_key(&name) && in_snapshot + held + entry.bytes() <= cap {
                held += entry.bytes();
                o.batch.coverage.insert(name, entry);
            }
        }
        self.inner.progress.set_waiting(held);
        o.last_flush = Some(Instant::now());
        o.last_cost = started.elapsed();
    }

    /// Flushes if the last flush was long enough ago, or `bytes` more have piled up.
    fn flush_if_due(&self, added: u64) {
        let due = {
            let mut o = self
                .inner
                .observed
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            o.bytes = o.bytes.saturating_add(added);
            let gap = OBSERVED_FLUSH_EVERY.max(o.last_cost.saturating_mul(4));
            o.bytes >= OBSERVED_FLUSH_BYTES || o.last_flush.is_none_or(|t| t.elapsed() >= gap)
        };
        if due {
            self.flush_observed();
        }
    }

    /// Queues the coverage of a cell (and, for a sequential file, the box of its shapes so far).
    fn queue_coverage(&self, name: String, entry: Arc<progress::ScanEntry>, seen: Option<Rect>) {
        let bytes = entry.bytes();
        let mut o = self
            .inner
            .observed
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if self.inner.kind == SkeletonKind::Sequential
            && let Some(seen) = seen
        {
            o.batch.scanning.insert(name.clone(), seen);
        }
        o.batch.coverage.insert(name, entry);
        o.bytes = o.bytes.saturating_add(bytes);
    }

    /// Flushes whatever the build has reported at once, however recently the last flush was.
    #[doc(hidden)]
    pub fn flush_progress(&self) {
        self.flush_observed();
    }

    /// Bytes of coverage grids being summed by a scan now; 0 when no build is in progress. For
    /// tests.
    #[doc(hidden)]
    pub fn summing_bytes(&self) -> u64 {
        self.inner.progress.summing_bytes()
    }

    /// Section files of an index being built that this skeleton holds open to read written
    /// tiles; 0 once the build has said it is publishing. For tests.
    #[doc(hidden)]
    pub fn open_section_handles(&self) -> usize {
        self.inner.progress.open_handles()
    }
}

/// Fills a `Sequential` skeleton from a build: each scanned cell becomes a decoded cell with its
/// box, layers and first instances (a cell that places more than the observer was given is
/// marked incomplete), and `names` turns `#n` into the names of the cellname table. A strict or
/// GDSII skeleton has its own ways to learn its cells (the name tables, the prepass) and is
/// changed by a build only in the geometry it is shown: scan coverage and written tiles.
impl BuildObserver for Skeleton {
    fn cell(&self, cell: &ScannedCell<'_>) {
        // Whatever the kind, the coverage of the cell's shapes is complete now.
        if let Some((name, entry, seen)) = self.inner.scan_end(cell.name) {
            self.queue_coverage(name, entry, seen);
        }
        if self.inner.kind != SkeletonKind::Sequential {
            self.flush_if_due(0);
            return;
        }
        let records = u32::try_from(cell.shape_records)
            .unwrap_or(u32::MAX)
            .max(u32::from(cell.own_bbox.is_some()));
        let placements: Vec<(String, Placement, Option<Rep>)> = cell
            .instances
            .iter()
            .map(|i| (shown_name(&i.child), i.placement, i.rep.clone()))
            .collect();
        let bytes = placements
            .iter()
            .map(|(n, _, rep)| {
                (n.len() + size_of::<(String, Placement, Option<Rep>)>()) as u64
                    + match rep {
                        Some(Rep::Explicit(o)) => (o.len() * size_of::<Point>()) as u64,
                        _ => 0,
                    }
            })
            .sum::<u64>()
            + 128;
        {
            let mut o = self
                .inner
                .observed
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            o.cells.push(ObservedCell {
                name: shown_name(cell.name),
                own: cell.own_bbox,
                records,
                layers: cell.layers.to_vec(),
                placements,
                truncated: cell.instances_truncated,
            });
        }
        self.flush_if_due(bytes);
    }

    fn names(&self, cells: &[(String, u64)]) {
        // The scan is over: whatever is waiting goes in, for every kind of file.
        self.flush_observed();
        if self.inner.kind != SkeletonKind::Sequential || cells.is_empty() {
            return;
        }
        self.inner.edit(|e| {
            for (name, number) in cells {
                e.rename(&format!("#{number}"), name);
            }
        });
    }

    fn wants_progressive(&self) -> bool {
        true
    }

    fn shape_boxes(&self, cell: &CellName, reached: u64, boxes: &[(LayerKey, Rect)]) {
        if let Some((name, entry, seen)) = self.inner.scan_boxes(cell, reached, boxes) {
            self.queue_coverage(name, entry, seen);
            self.flush_if_due(0);
        }
    }

    fn tiles_written(&self, cell: &str, tiles: &WrittenTiles<'_>) {
        let Some((name, written)) = self.inner.written_tiles(cell, tiles) else {
            return;
        };
        let mut o = self
            .inner
            .observed
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        o.batch.written.push((name, written));
        drop(o);
        self.flush_if_due(0);
    }

    fn publishing(&self) {
        // What the build has told so far is put in, except tiles that are about to be gone, and
        // then the files are let go of.
        self.inner
            .observed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .batch
            .written
            .clear();
        self.flush_observed();
        self.inner.close_sections();
    }
}

impl Inner {
    fn snapshot(&self) -> Arc<SkeletonSnapshot> {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn edit(&self, f: impl FnOnce(&mut SkeletonEdit)) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let mut edit = state.edit();
        f(&mut edit);
        if edit.is_dirty() {
            *state = Arc::new(edit.finish());
            self.generation.fetch_add(1, Ordering::Release);
        }
    }

    /// Replaces the snapshot with one made without a file (another of the same skeleton).
    fn install(&self, snapshot: SkeletonSnapshot) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        *state = Arc::new(snapshot);
        self.generation.fetch_add(1, Ordering::Release);
    }

    fn source(&self) -> Result<Source<'_>, IndexError> {
        Source::open_counted(self.mapped.bytes(), &self.read, self.counters.clone())
    }
}

/// What reading a file's tables gives: its kind, the snapshot, and a strict file's cellname
/// reference numbers.
type Opened = (SkeletonKind, SkeletonSnapshot, Vec<(u64, CellId)>);

fn open_snapshot(
    src: &Source<'_>,
    bytes: &[u8],
    opts: &SkeletonOptions,
) -> Result<Opened, IndexError> {
    match src {
        Source::Gds { .. } => {
            let meters = src.gds_header()?.expect("a GDSII source").meters_per_dbu;
            let builder = SkeletonBuilder::with_budget(meters, opts.memory_budget)
                .on_demand_peak(opts.on_demand_peak);
            // A gzip-wrapped stream has no spans to read a cell by without inflating it whole.
            let kind = if src.is_gzip() {
                SkeletonKind::Sequential
            } else {
                SkeletonKind::Gds
            };
            Ok((kind, builder.build(), Vec::new()))
        }
        Source::Oasis { features, .. } => {
            let meters = 1e-6 / features.unit;
            let mut builder = SkeletonBuilder::with_budget(meters, opts.memory_budget)
                .on_demand_peak(opts.on_demand_peak);
            let Some(cells) = src.strict_cells()? else {
                return Ok((SkeletonKind::Sequential, builder.build(), Vec::new()));
            };
            // The names are the one thing a snapshot cannot drop, so a file with more than the
            // share allows is refused before anything is built. (The reader refused most such
            // files while reading; this is the exact charge.)
            let need: u64 = cells.iter().map(|(n, _)| cell_cost(n)).sum();
            if need > opts.memory_budget {
                return Err(IndexError::TablesOverBudget {
                    what: "skeleton cell names",
                    more_than: false,
                    need,
                    limit: opts.memory_budget,
                    budget: opts.memory_budget,
                    suggested: need.div_ceil(1 << 20).saturating_mul(1 << 20),
                });
            }
            let end = features
                .table_offsets
                .map_or(bytes.len() as u64, |t| first_table(&t, bytes.len() as u64));
            let ranges = cell_ranges(&cells, end);
            // The boxes come in the cells' table order. Each list of names is consumed as it is
            // zipped, so at most two lists and the builder hold names at once.
            let mut boxes = src.strict_bounding_boxes()?.unwrap_or_default().into_iter();
            for ((name, offset), range) in cells.into_iter().zip(ranges) {
                let bbox = boxes
                    .next()
                    .filter(|(n, _)| *n == name)
                    .and_then(|(_, b)| b);
                builder.define(&name, bbox, range, offset.is_none());
            }
            let snapshot = builder.build();
            // The reference numbers an instance in a cell may name its child by.
            let mut numbers: Vec<(u64, CellId)> = src
                .strict_cell_numbers()?
                .map(|(cells, _)| cells)
                .unwrap_or_default()
                .into_iter()
                .filter_map(|(name, n)| snapshot.cell_by_name(&name).map(|id| (n, id)))
                .collect();
            numbers.sort_by_key(|&(n, _)| n);
            numbers.dedup_by_key(|&mut (n, _)| n);
            Ok((SkeletonKind::Strict, snapshot, numbers))
        }
    }
}

/// The offset of the first table of the file, or `end` if it has none: where the last cell's
/// bytes stop.
fn first_table(t: &rectilis_oasis::TableOffsets, end: u64) -> u64 {
    [
        t.cellname,
        t.textstring,
        t.propname,
        t.propstring,
        t.layername,
        t.xname,
    ]
    .iter()
    .map(|&(_, o)| o)
    .filter(|&o| o != 0)
    .min()
    .map_or(end, |o| o.min(end))
}

/// For each cell, from its offset to the next offset above it (to `end` for the last).
fn cell_ranges(cells: &[StrictCell], end: u64) -> Vec<Option<Range<u64>>> {
    let mut offsets: Vec<u64> = cells.iter().filter_map(|(_, o)| *o).collect();
    offsets.sort_unstable();
    offsets.dedup();
    cells
        .iter()
        .map(|(_, o)| {
            let start = (*o)?;
            let at = offsets.partition_point(|&x| x <= start);
            let stop = offsets.get(at).copied().unwrap_or(end).max(start);
            Some(start..stop)
        })
        .collect()
}

// ---------------------------------------------------------------------------------------
// The preview cache.
// ---------------------------------------------------------------------------------------

type CacheKey = (u64, CellId, u32);

struct CacheEntry {
    value: Arc<dyn Any + Send + Sync>,
    bytes: u64,
    tick: u64,
}

#[derive(Default)]
struct CacheInner {
    map: HashMap<CacheKey, CacheEntry>,
    by_tick: BTreeMap<u64, CacheKey>,
    used: u64,
    tick: u64,
    capacity: u64,
}

impl CacheInner {
    /// Evicts the least recently used until `bytes` more fit.
    fn make_room(&mut self, bytes: u64) {
        while self.used.saturating_add(bytes) > self.capacity {
            let Some((&tick, &oldest)) = self.by_tick.iter().next() else {
                break;
            };
            self.by_tick.remove(&tick);
            if let Some(e) = self.map.remove(&oldest) {
                self.used -= e.bytes;
            }
        }
    }
}

/// What a preview keeps between queries: a value per (skeleton identity, cell, version), bounded
/// in bytes, least recently used first out. A different type from [`crate::qcache::QueryCache`],
/// whose entries belong to an index; a cell's version moving makes its entries unreachable (they
/// age out).
pub struct PreviewCache {
    inner: Mutex<CacheInner>,
}

impl PreviewCache {
    /// An empty cache holding at most `capacity` bytes.
    pub fn new(capacity: u64) -> PreviewCache {
        PreviewCache {
            inner: Mutex::new(CacheInner {
                capacity,
                ..CacheInner::default()
            }),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, CacheInner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// How many bytes it may hold.
    pub fn capacity(&self) -> u64 {
        self.lock().capacity
    }

    /// Changes the capacity, evicting the least recently used entries until what is kept fits.
    pub fn set_capacity(&self, capacity: u64) {
        let mut g = self.lock();
        g.capacity = capacity;
        g.make_room(0);
    }

    /// The bytes the entries are charged at.
    pub fn used_bytes(&self) -> u64 {
        self.lock().used
    }

    /// How many answers it holds.
    pub fn len(&self) -> usize {
        self.lock().map.len()
    }

    /// Whether it holds none.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The value kept for (`identity`, `cell`, `version`) if it is a `T`; the entry becomes the
    /// most recently used.
    pub fn get<T: Any + Send + Sync>(
        &self,
        identity: u64,
        cell: CellId,
        version: u32,
    ) -> Option<Arc<T>> {
        let mut g = self.lock();
        let inner = &mut *g;
        let key = (identity, cell, version);
        let e = inner.map.get_mut(&key)?;
        let value = e.value.clone().downcast::<T>().ok()?;
        inner.by_tick.remove(&e.tick);
        inner.tick += 1;
        e.tick = inner.tick;
        inner.by_tick.insert(inner.tick, key);
        Some(value)
    }

    /// Keeps `value`, charged `bytes`, for (`identity`, `cell`, `version`), replacing any entry
    /// there and evicting the least recently used until it fits. `false` (and nothing kept) when
    /// `bytes` alone is over the capacity.
    pub fn insert<T: Any + Send + Sync>(
        &self,
        identity: u64,
        cell: CellId,
        version: u32,
        value: Arc<T>,
        bytes: u64,
    ) -> bool {
        let mut g = self.lock();
        let inner = &mut *g;
        if bytes > inner.capacity {
            return false;
        }
        let key = (identity, cell, version);
        if let Some(old) = inner.map.remove(&key) {
            inner.by_tick.remove(&old.tick);
            inner.used -= old.bytes;
        }
        inner.make_room(bytes);
        inner.tick += 1;
        let tick = inner.tick;
        inner.by_tick.insert(tick, key);
        inner.used += bytes;
        inner.map.insert(key, CacheEntry { value, bytes, tick });
        true
    }
}

// ---------------------------------------------------------------------------------------
// The preview walk.
// ---------------------------------------------------------------------------------------

/// What a preview query may share with others and be ended by.
#[derive(Clone, Copy, Default)]
pub struct PreviewContext<'a> {
    /// Kept between queries of one skeleton. The outline walk of this stage keeps nothing in it.
    pub cache: Option<&'a PreviewCache>,
    /// Ends the query when cancelled; see [`QueryStats::cancelled`].
    pub cancel: Option<&'a CancelFlag>,
}

/// What a preview query did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PreviewStats {
    /// What the query itself did: what it read, and whether it was cut short.
    pub stats: QueryStats,
    /// Every cell the walk read or reported, with its version, in order of first meeting: when
    /// [`SkeletonSnapshot::unchanged`] holds for them, the answer would be the same. `None` when
    /// they were more than [`MAX_DEPS`], or the walk ended early: always rebuild.
    pub deps: Option<Vec<(CellId, u32)>>,
}

/// A cell being walked, and where in its placements the walk is.
struct Frame<'a> {
    cell: CellId,
    t: Transform,
    /// The region in the cell's coordinates, widened (for culling) and as it is (for counts).
    cr: Option<Rect>,
    er: Option<Rect>,
    level: u32,
    next: usize,
    active: Option<Active<'a>>,
}

/// The copies of one placement not yet visited.
struct Active<'a> {
    place: &'a Placed,
    offsets: Offsets<'a>,
}

struct Preview<'a, 's> {
    snap: &'a SkeletonSnapshot,
    q: &'a Query,
    opts: &'a QueryOptions,
    cancel: Option<&'a CancelFlag>,
    sink: &'s mut dyn QuerySink,
    /// The skeleton the snapshot belongs to, when the query is made through it: where the shapes
    /// of decoded cells are, and who decodes a cell on demand.
    dec: Option<&'a Arc<Inner>>,
    stats: QueryStats,
    boxes: Vec<crate::query::CellBox>,
    shapes: BTreeMap<LayerKey, ShapeBatch>,
    texts: Vec<TextHit>,
    dens: Vec<Density>,
    /// Bytes the polygons and texts waiting for the next event take.
    pending: u64,
    scratch: Vec<Point>,
    /// The content of the last cell met, `None` for a cell with none: a walk holds one cell's
    /// shapes at a time.
    last_content: Option<(u32, Option<Arc<prepass::Content>>)>,
    /// Cells this walk has asked to have decoded.
    asked: HashSet<u32>,
    /// Textstrings of a strict file by reference number, as far as they have been needed.
    strings: HashMap<u64, Option<String>>,
    tested: u64,
    deps: Vec<(CellId, u32)>,
    seen: HashSet<u32>,
    deps_over: bool,
    stopped: bool,
}

impl SkeletonSnapshot {
    /// Answers the flat form of `q` from what the snapshot knows: a cell that is not decoded,
    /// that is past `q.depth`, or that is below the level of detail (`q.min_feature`) is one
    /// [`crate::query::CellBox`]; one that is decoded is walked through its placements. A cell
    /// whose box is unknown reports nothing. A cell met again below itself is reported as a box
    /// and not entered, so a cycle ends at the first repeat. Honours `top`, `transform`,
    /// `region`, `depth`, `min_feature`, `opts.max_instances`, `opts.max_depth` (capped by
    /// [`MAX_WALK_DEPTH`], past which is `DepthExceeded`) and `ctx.cancel`; layers and texts are
    /// not known to a skeleton and are ignored. [`ResultForm::Hierarchical`] is `Unsupported`.
    ///
    /// The walk keeps its own stack, so it needs no more native stack than a flat loop.
    pub fn query(
        &self,
        q: &Query,
        opts: &QueryOptions,
        ctx: PreviewContext<'_>,
        sink: &mut dyn QuerySink,
    ) -> Result<PreviewStats, IndexError> {
        self.query_through(q, opts, ctx, None, sink)
    }

    fn query_through(
        &self,
        q: &Query,
        opts: &QueryOptions,
        ctx: PreviewContext<'_>,
        dec: Option<&Arc<Inner>>,
        sink: &mut dyn QuerySink,
    ) -> Result<PreviewStats, IndexError> {
        if q.form == ResultForm::Hierarchical {
            return Err(IndexError::Unsupported(
                "a preview answers the flat form only".to_string(),
            ));
        }
        let mut w = Preview {
            snap: self,
            q,
            opts,
            cancel: ctx.cancel,
            sink,
            dec,
            stats: QueryStats::default(),
            boxes: Vec::new(),
            shapes: BTreeMap::new(),
            texts: Vec::new(),
            dens: Vec::new(),
            pending: 0,
            scratch: Vec::new(),
            last_content: None,
            asked: HashSet::new(),
            strings: HashMap::new(),
            tested: 0,
            deps: Vec::new(),
            seen: HashSet::new(),
            deps_over: false,
            stopped: false,
        };
        let result = w.run();
        w.flush();
        result?;
        let complete = !w.stats.stopped && !w.deps_over;
        Ok(PreviewStats {
            stats: w.stats,
            deps: complete.then_some(w.deps),
        })
    }
}

impl<'a> Preview<'a, '_> {
    fn touch(&mut self, id: CellId) {
        if self.deps_over || !self.seen.insert(id.0) {
            return;
        }
        if self.deps.len() >= MAX_DEPS {
            self.deps_over = true;
            self.deps = Vec::new();
            return;
        }
        self.deps.push((id, self.snap.version(id)));
    }

    fn overflow(&self, id: CellId) -> IndexError {
        IndexError::CoordinateOverflow {
            cell: self
                .snap
                .cell(id)
                .map_or_else(String::new, |c| c.name.clone()),
        }
    }

    fn budget(&self) -> u64 {
        self.opts.max_instances.saturating_sub(self.tested)
    }

    fn spend(&mut self, tested: u64, exceeded: bool) -> Result<(), IndexError> {
        self.tested = self.tested.saturating_add(tested);
        if exceeded || self.tested > self.opts.max_instances {
            return Err(IndexError::BudgetExceeded {
                what: crate::query::INSTANCES_TESTED,
            });
        }
        Ok(())
    }

    fn stop(&mut self) {
        self.stopped = true;
        self.stats.stopped = true;
    }

    fn check_cancel(&mut self) -> bool {
        if self.stopped {
            return true;
        }
        if self.cancel.is_some_and(CancelFlag::is_cancelled) {
            self.stop();
            self.stats.cancelled = true;
            return true;
        }
        false
    }

    fn send(&mut self, e: QueryEvent) {
        if self.stopped {
            return;
        }
        match &e {
            QueryEvent::Shapes(b) => self.stats.shapes += (b.starts.len() - 1) as u64,
            QueryEvent::Texts(v) => self.stats.texts += v.len() as u64,
            QueryEvent::Densities(v) => self.stats.densities += v.len() as u64,
            QueryEvent::Coverage(v) => self.stats.coverage_grids += v.len() as u64,
            _ => {}
        }
        if self.sink.event(e) == Control::Stop {
            self.stop();
        }
    }

    fn flush_boxes(&mut self) {
        if self.boxes.is_empty() {
            return;
        }
        let v = std::mem::take(&mut self.boxes);
        if self.sink.event(QueryEvent::CellBoxes(v)) == Control::Stop {
            self.stop();
        }
    }

    fn flush_shapes(&mut self) {
        self.pending = 0;
        for (_, batch) in std::mem::take(&mut self.shapes) {
            if batch.starts.len() > 1 {
                self.send(QueryEvent::Shapes(batch));
            }
        }
        if !self.texts.is_empty() {
            let texts = std::mem::take(&mut self.texts);
            self.send(QueryEvent::Texts(texts));
        }
    }

    /// Sends everything waiting: shapes and texts, then densities and boxes.
    fn flush(&mut self) {
        self.flush_shapes();
        if !self.dens.is_empty() {
            let v = std::mem::take(&mut self.dens);
            self.send(QueryEvent::Densities(v));
        }
        self.flush_boxes();
    }

    fn emit(&mut self, cell: CellId, bbox: Rect, count: u64, cut: crate::query::Cut) {
        self.stats.cell_boxes += 1;
        let child_area = self
            .snap
            .cell(cell)
            .and_then(|c| c.bbox)
            .map_or(0, |r| r.area());
        self.boxes.push(crate::query::CellBox {
            cell,
            bbox,
            count,
            area: None,
            child_area,
            cut,
        });
        if self.boxes.len() >= self.opts.batch_shapes.max(1) {
            self.flush_boxes();
        }
    }

    /// Whether a cell whose longest side is `side` in output units is big enough on screen to be
    /// worth decoding: at least `lod_raster_px` pixels (any size when the query is exact).
    fn wants(&self, side: u64) -> bool {
        let px = u128::from(self.opts.lod_raster_px.max(1));
        u128::from(side) >= px * u128::from(self.q.min_feature)
    }

    /// Asks the skeleton to decode `id`, once per walk. The cell stays an outline in this walk:
    /// its version moves when the decode lands, and an answer built from the old one is built
    /// again.
    fn ask(&mut self, id: CellId) {
        if let Some(dec) = self.dec
            && self.asked.insert(id.0)
        {
            dec.request(self.snap, id);
        }
    }

    /// Asks for the cells below `top` that nothing is known of, in order of meeting.
    fn discover(&mut self, top: CellId) {
        let snap = self.snap;
        let mut stack = vec![top];
        let mut seen: HashSet<u32> = HashSet::new();
        while let Some(c) = stack.pop() {
            if !seen.insert(c.0) || seen.len() > MAX_DEPS {
                continue;
            }
            let Some(cell) = snap.cell(c) else { continue };
            if cell.ghost {
                continue;
            }
            self.touch(c);
            if !cell.decoded {
                if cell.bbox.is_none() {
                    self.ask(c);
                }
                continue;
            }
            if let Some(l) = snap.links(c) {
                stack.extend(l.placed.iter().rev().map(|p| p.child));
            }
        }
    }

    /// The shapes and texts of a decoded cell, if the cache has them (and, for a cell decoded but
    /// no longer in the cache, asks for them again).
    fn content(&mut self, id: CellId) -> Option<Arc<prepass::Content>> {
        let dec = self.dec?;
        if let Some((at, c)) = &self.last_content
            && *at == id.0
        {
            return c.clone();
        }
        let snap = self.snap;
        let found = dec
            .cache
            .get::<prepass::Content>(snap.identity, id, snap.content_version(id));
        if found.is_none() && snap.cell(id).is_some_and(|c| c.decoded) {
            self.ask(id);
        }
        self.last_content = Some((id.0, found.clone()));
        found
    }

    /// The size of the cells shapes below the level of detail are sorted into, in output units.
    fn density_pitch(&self, min_feature: u64) -> u64 {
        if self.opts.lod_tile_px > 0 {
            min_feature.saturating_mul(DENSITY_CELL_PX)
        } else {
            0
        }
    }

    /// Emits the shapes (and the texts of a query that wants them) of `cell`, placed by `t`,
    /// as the index does for an untiled cell: those under the level of detail are summed into
    /// densities.
    fn own_cell(
        &mut self,
        cell: CellId,
        t: &Transform,
        cr: Option<&Rect>,
        er: Option<&Rect>,
    ) -> Result<(), IndexError> {
        // Tiles the build has written are exact and cheaper than a decode, but carry no texts: a
        // query for texts of a cell whose decoded content has some uses that content.
        let texts_decoded = self.q.texts && self.content(cell).is_some_and(|c| !c.texts.is_empty());
        if !texts_decoded && self.own_written(cell, t, cr, er)? {
            return Ok(());
        }
        let Some(content) = self.content(cell) else {
            // Decoded, with shapes that are not in the cache (asked for again, or past what it
            // holds): what the scan found of them, else its outline, so it does not vanish.
            if self.dec.is_some() && self.snap.records(cell) > 0 {
                if self.own_scan(cell, t)? {
                    return Ok(());
                }
                self.outline(cell, t);
            }
            return Ok(());
        };
        if content.shapes.is_empty() && content.texts.is_empty() {
            return Ok(());
        }
        let min_feature = self.q.min_feature;
        let mut dens = Dens::sorted(
            None,
            self.density_pitch(min_feature),
            self.q.region.as_ref(),
        );
        for s in &content.shapes {
            self.shape(s, t, (cr, er), min_feature, &mut dens, cell)?;
            if self.stopped {
                return Ok(());
            }
        }
        if self.q.texts {
            for tx in &content.texts {
                self.text(&content, tx, t, cr, cell)?;
                if self.stopped {
                    return Ok(());
                }
            }
        }
        let region = self.q.region;
        dens.finish(region.as_ref(), &mut self.dens);
        if self.dens.len() >= self.opts.batch_shapes.max(1) {
            let v = std::mem::take(&mut self.dens);
            self.send(QueryEvent::Densities(v));
        }
        Ok(())
    }

    /// Reports the box of `cell` placed by `t`, cut to the region, as one outline.
    fn outline(&mut self, cell: CellId, t: &Transform) {
        let Some(b) = self.snap.cell(cell).and_then(|c| c.bbox) else {
            return;
        };
        let Some(out) = t.apply_rect(&b) else { return };
        let clipped = match &self.q.region {
            Some(r) => match out.intersection(r) {
                Some(c) => c,
                None => return,
            },
            None => out,
        };
        self.emit(cell, clipped, 1, crate::query::Cut::Preview);
    }

    /// Emits (or sums into `dens`) the copies of one shape.
    fn shape(
        &mut self,
        s: &Shape,
        t: &Transform,
        (cr, er): (Option<&Rect>, Option<&Rect>),
        min_feature: u64,
        dens: &mut Dens,
        cell: CellId,
    ) -> Result<(), IndexError> {
        if !self.q.layers.allows(s.key) {
            return Ok(());
        }
        let base = s.geometry.bbox();
        if let (Some(cr), Some(e)) = (cr, rep_bbox(&base, s.rep.as_ref()))
            && !e.intersects(cr)
        {
            return Ok(());
        }
        let region = self.q.region;
        let mut buf = std::mem::take(&mut self.scratch);
        let r = (|| {
            if min_feature > 0 && s.rep.is_some() {
                // The first copy stands for all of them: too small, and the whole repetition
                // is summed without visiting its copies.
                transform_geometry(&s.geometry, t, Point::new(0, 0), &mut buf)
                    .ok_or_else(|| self.overflow(cell))?;
                let first =
                    Rect::bounding(buf.iter().copied()).ok_or_else(|| self.overflow(cell))?;
                if first.max_side() < min_feature {
                    let (n, tested, exceeded) =
                        count_offsets(&base, s.rep.as_ref(), er, self.budget());
                    self.spend(tested, exceeded)?;
                    if n > 0 {
                        let whole = rep_bbox(&base, s.rep.as_ref())
                            .and_then(|e| t.apply_rect(&e))
                            .and_then(|e| region.map_or(Some(e), |r| e.intersection(&r)));
                        let each = area_of(&first);
                        let area = whole
                            .as_ref()
                            .map_or(0, |w| area_of(w).min(each.saturating_mul(n)));
                        dens.add(s.key, n, area, whole);
                    }
                    return Ok(());
                }
            }
            let mut offsets =
                Offsets::new(&base, s.rep.as_ref(), cr, self.budget()).with_cancel(self.cancel);
            for off in offsets.by_ref() {
                transform_geometry(&s.geometry, t, off, &mut buf)
                    .ok_or_else(|| self.overflow(cell))?;
                let bb = Rect::bounding(buf.iter().copied()).ok_or_else(|| self.overflow(cell))?;
                if region.is_some_and(|r| !bb.intersects(&r)) {
                    continue;
                }
                if min_feature > 0 && bb.max_side() < min_feature {
                    dens.add(s.key, 1, area_of(&bb), Some(bb));
                    continue;
                }
                self.emit_polygon(s.key, &buf);
                if self.stopped {
                    break;
                }
            }
            if offsets.cancelled {
                self.stop();
                self.stats.cancelled = true;
            }
            self.spend(offsets.tested, offsets.exceeded)
        })();
        self.scratch = buf;
        r
    }

    fn emit_polygon(&mut self, key: LayerKey, points: &[Point]) {
        let limit = self.opts.batch_shapes.max(1);
        let full = self
            .shapes
            .get(&key)
            .is_some_and(|b| b.points.len() + points.len() > u32::MAX as usize);
        if full && let Some(b) = self.shapes.remove(&key) {
            self.pending = self.pending.saturating_sub(batch_bytes(&b));
            self.send(QueryEvent::Shapes(b));
        }
        let batch = self.shapes.entry(key).or_insert_with(|| ShapeBatch {
            key,
            starts: vec![0],
            points: Vec::new(),
        });
        batch.points.extend_from_slice(points);
        batch.starts.push(batch.points.len() as u32);
        self.pending = self
            .pending
            .saturating_add((size_of_val(points) + size_of::<u32>()) as u64);
        if batch.starts.len() > limit
            && let Some(b) = self.shapes.remove(&key)
        {
            self.pending = self.pending.saturating_sub(batch_bytes(&b));
            self.send(QueryEvent::Shapes(b));
        }
        self.flush_if_full();
    }

    /// Sends what is waiting once it takes more than [`PENDING_BYTES`].
    fn flush_if_full(&mut self) {
        if self.pending > PENDING_BYTES && !self.stopped {
            self.flush_shapes();
        }
    }

    /// The string of a text: in place, or by its reference number in a strict file's table.
    fn text_string(
        &mut self,
        content: &prepass::Content,
        s: &crate::source::CellName,
    ) -> Option<String> {
        use crate::source::CellName;
        let n = match s {
            CellName::Name(s) => return Some(s.clone()),
            CellName::Number(n) => *n,
        };
        if !self.strings.contains_key(&n) {
            let used: HashSet<u64> = content
                .texts
                .iter()
                .filter_map(|t| match t.string {
                    CellName::Number(n) => Some(n),
                    CellName::Name(_) => None,
                })
                .collect();
            for &u in &used {
                self.strings.entry(u).or_insert(None);
            }
            let found = self
                .dec
                .and_then(|dec| dec.source().ok())
                .and_then(|src| src.strict_text_strings(&used).ok().flatten());
            for (num, string) in found.unwrap_or_default() {
                self.strings.insert(num, Some(string));
            }
        }
        self.strings.get(&n).cloned().flatten()
    }

    fn text(
        &mut self,
        content: &prepass::Content,
        tx: &crate::source::TextRaw,
        t: &Transform,
        cr: Option<&Rect>,
        cell: CellId,
    ) -> Result<(), IndexError> {
        if !self.q.layers.allows(tx.key) {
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
        let Some(string) = self.text_string(content, &tx.string) else {
            return Ok(());
        };
        let region = self.q.region;
        let mut offsets =
            Offsets::new(&base, tx.rep.as_ref(), cr, self.budget()).with_cancel(self.cancel);
        for off in offsets.by_ref() {
            let (Ok(x), Ok(y)) = (
                i64::try_from(i128::from(tx.at.x) + i128::from(off.x)),
                i64::try_from(i128::from(tx.at.y) + i128::from(off.y)),
            ) else {
                return Err(self.overflow(cell));
            };
            let at = t.apply(Point::new(x, y));
            if region.is_some_and(|r| !r.contains(at)) {
                continue;
            }
            self.pending = self
                .pending
                .saturating_add((string.len() + size_of::<TextHit>()) as u64);
            self.texts.push(TextHit {
                key: tx.key,
                string: string.clone(),
                at,
            });
            self.flush_if_full();
            if self.stopped {
                break;
            }
            if self.texts.len() >= self.opts.batch_shapes.max(1) {
                self.flush_shapes();
                if self.stopped {
                    break;
                }
            }
        }
        if offsets.cancelled {
            self.stop();
            self.stats.cancelled = true;
        }
        self.spend(offsets.tested, offsets.exceeded)
    }

    /// Reach, in output units, under which a placement is a box and not entered.
    fn reach(&self) -> u128 {
        u128::from(self.opts.lod_instance_px.max(1)) * u128::from(self.q.min_feature)
    }

    fn frame(&self, cell: CellId, t: Transform, level: u32) -> Frame<'a> {
        let (cr, er) = match self.q.region.as_ref().and_then(|r| cell_region_of(&t, r)) {
            Some((wide, exact)) => (Some(wide), Some(exact)),
            None => (None, None),
        };
        Frame {
            cell,
            t,
            cr,
            er,
            level,
            next: 0,
            active: None,
        }
    }

    fn run(&mut self) -> Result<(), IndexError> {
        let q = self.q;
        let snap = self.snap;
        let Some(top) = snap.cell(q.top) else {
            return Err(IndexError::UnknownCell(format!("#{}", q.top.0)));
        };
        self.touch(q.top);
        let Some(bbox) = top.bbox.filter(|_| !top.ghost) else {
            // Nothing says how big the top is until the cells below it are decoded (or, for a
            // cell that places more than a scan reports, until the index lands). Its own shapes
            // can still be drawn from the build's coverage or tiles.
            if !top.ghost {
                let first = self.frame(q.top, q.transform, 0);
                self.own_progressive(q.top, &first.t, first.cr.as_ref(), first.er.as_ref())?;
            }
            // Ask for the ones nothing is known of.
            self.discover(q.top);
            return Ok(());
        };
        let out = q
            .transform
            .apply_rect(&bbox)
            .ok_or_else(|| self.overflow(q.top))?;
        let clipped = match &q.region {
            Some(r) => match out.intersection(r) {
                Some(b) => b,
                None => return Ok(()),
            },
            None => out,
        };
        let small = q.min_feature > 0 && u128::from(out.max_side()) < self.reach();
        if !top.decoded && self.wants(out.max_side()) {
            self.ask(q.top);
        }
        if small || !(top.decoded && top.placements_complete) {
            if !small {
                let first = self.frame(q.top, q.transform, 0);
                let (cr, er) = (first.cr.as_ref(), first.er.as_ref());
                if self.own_progressive(q.top, &first.t, cr, er)? {
                    return Ok(());
                }
            }
            let cut = if small {
                crate::query::Cut::Detail
            } else {
                crate::query::Cut::Preview
            };
            self.emit(q.top, clipped, 1, cut);
            return Ok(());
        }
        let limit = self.opts.max_depth.min(MAX_WALK_DEPTH);
        let first = self.frame(q.top, q.transform, 0);
        self.own_cell(q.top, &first.t, first.cr.as_ref(), first.er.as_ref())?;
        let mut frames: Vec<Frame<'a>> = vec![first];
        let mut on_path: HashSet<u32> = HashSet::from([q.top.0]);
        while !frames.is_empty() {
            if self.check_cancel() {
                break;
            }
            let Some(f) = frames.last_mut() else { break };
            if let Some(active) = f.active.as_mut() {
                match active.offsets.next() {
                    Some(off) => {
                        let ct = active.place.placement.transform(off).then(&f.t);
                        let (child, level) = (active.place.child, f.level + 1);
                        self.stats.instances_visited += 1;
                        let next = self.frame(child, ct, level);
                        on_path.insert(child.0);
                        let at = (next.t, next.cr, next.er);
                        frames.push(next);
                        self.own_cell(child, &at.0, at.1.as_ref(), at.2.as_ref())?;
                    }
                    None => {
                        let (tested, exceeded, cancelled) = (
                            active.offsets.tested,
                            active.offsets.exceeded,
                            active.offsets.cancelled,
                        );
                        f.active = None;
                        self.spend(tested, exceeded)?;
                        if cancelled {
                            self.stop();
                            self.stats.cancelled = true;
                        }
                    }
                }
                continue;
            }
            let Some(place) = snap.links(f.cell).and_then(|l| l.placed.get(f.next)) else {
                on_path.remove(&f.cell.0);
                frames.pop();
                continue;
            };
            f.next += 1;
            self.placement(f, place, limit, &on_path)?;
        }
        Ok(())
    }

    /// One placement of the cell in `f`: reported as a box, or set up to be entered copy by copy.
    fn placement(
        &mut self,
        f: &mut Frame<'a>,
        place: &'a Placed,
        limit: u32,
        on_path: &HashSet<u32>,
    ) -> Result<(), IndexError> {
        let snap = self.snap;
        self.touch(place.child);
        let Some(child) = snap.cell(place.child) else {
            return Ok(());
        };
        let Some(cbox) = child.bbox.filter(|_| !child.ghost) else {
            if !child.decoded && !child.ghost {
                self.ask(place.child);
            }
            return Ok(());
        };
        let base = place
            .placement
            .transform(Point::new(0, 0))
            .apply_rect(&cbox)
            .ok_or_else(|| self.overflow(f.cell))?;
        let exp = rep_bbox(&base, place.rep.as_ref()).ok_or_else(|| self.overflow(f.cell))?;
        if f.cr.as_ref().is_some_and(|cr| !exp.intersects(cr)) {
            return Ok(());
        }
        let boundary = f.level >= self.q.depth;
        let side = f.t.apply_rect(&base).map(|b| b.max_side());
        let small = self.q.min_feature > 0 && side.is_some_and(|s| u128::from(s) < self.reach());
        if !child.decoded && !child.ghost && side.is_some_and(|s| self.wants(s)) {
            self.ask(place.child);
        }
        let cycle = on_path.contains(&place.child.0);
        let unread = !(child.decoded && child.placements_complete);
        let cut = if boundary {
            Some(crate::query::Cut::Depth)
        } else if cycle {
            Some(crate::query::Cut::Cycle)
        } else if small {
            Some(crate::query::Cut::Detail)
        } else if unread {
            Some(crate::query::Cut::Preview)
        } else {
            None
        };
        if let Some(cut) = cut {
            let out = f.t.apply_rect(&exp).ok_or_else(|| self.overflow(f.cell))?;
            let bbox = match &self.q.region {
                Some(r) => match out.intersection(r) {
                    Some(b) => b,
                    None => return Ok(()),
                },
                None => out,
            };
            let (count, tested, exceeded) =
                count_offsets(&base, place.rep.as_ref(), f.er.as_ref(), self.budget());
            self.spend(tested, exceeded)?;
            if count > 0 {
                self.emit(place.child, bbox, count, cut);
            }
            return Ok(());
        }
        if f.level + 1 > limit {
            return Err(IndexError::DepthExceeded { limit });
        }
        let offsets = Offsets::new(&base, place.rep.as_ref(), f.cr.as_ref(), self.budget())
            .with_cancel(self.cancel);
        f.active = Some(Active { place, offsets });
        Ok(())
    }
}
