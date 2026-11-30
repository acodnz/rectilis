// SPDX-License-Identifier: MIT OR Apache-2.0
//! Progressive geometry: what a preview shows of a cell while the index that will hold it is still
//! being built.
//!
//! On-demand decoding (see `prepass`) reaches only small cells, and never reads a non-strict file
//! in pieces. A huge flat cell, or any cell of a non-strict file, gets its picture from the
//! build, through the observer, in two ways:
//!
//! - **Scan coverage.** While a cell is scanned, the build hands over the bounding box of each
//!   shape (`BuildObserver::shape_boxes`). The skeleton sums their areas into a grid of
//!   [`SCAN_SIDE`] squared cells per layer over a square extent whose side is a power of two,
//!   which doubles (folding 2 x 2 cells into one) when a box falls outside it. The grids are
//!   published as a [`ScanCoverage`] when the cell ends and, for a cell that takes long to scan,
//!   at doubling steps of the source offset reached up to every `PUBLISH_STEP` bytes. Each
//!   publication moves the cell's version.
//! - **Written tiles.** Once a cell's tiles have been copied into the index's section files
//!   (`BuildObserver::tiles_written`), the preview reads its parts from there, exactly as a query
//!   of the index would. The skeleton keeps read handles to the two section files it needs, in a
//!   registry of its own and not in any snapshot, so that a snapshot a tile still holds cannot
//!   keep a file open. `BuildObserver::publishing` closes them.
//!
//! A cell is drawn from the first of these it has: written tiles, decoded content, scan coverage,
//! its outline. Not done: refining one cell part by part while it is being tiled. The tile parts
//! of a cell are produced only by the final merge at the end of its tiling, and a region of the
//! loose quadtree is complete only when every level that could hold its shapes is written, so a
//! partly written set would undercount. Scan coverage stays until all of the cell's tiles are in.
//!
//! Memory: the grids a cell is accumulating (`f64` per cell per layer, at most [`MAX_LAYERS`] and
//! a pool) exist only while it is scanned, so at most one set per scan worker; published grids and
//! the directories of written tiles are charged to the skeleton's share, together at most a
//! quarter of it (`SHARE_DIVISOR`). A cell that does not fit keeps its outline. The build
//! charges nothing for any of this and passes the boxes through a fixed buffer per worker, so
//! whether it is refused never depends on an observer.
//!
//! Determinism: what a walk draws is a function of its snapshot, and the grids published for a
//! file are the same whatever the thread count. Which snapshot holds which publication depends
//! on timing (flushes are gated), and, near the share limit, so does which cells get a grid at
//! all (`room_for` reads what is held when a cell asks): that is visibility only.
//!
//! A cell keeps its first boxes, and no grid, until it has `MIN_SHAPES` of them: most cells of a
//! hierarchy are small, and a grid costs 32 KiB a layer and a doubling of its extent a few more.

use std::collections::HashMap;
use std::fs::File;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock};

use rectilis_geom::{Point, Rect, Transform};

use super::{BoxSource, Inner, Preview, SkeletonEdit};
use crate::blocks::MAX_RECORD_FOOTPRINT;
use crate::coverage;
use crate::error::IndexError;
use crate::format::{COVERAGE_GRID, TileRecord, TileSummaryRecord};
use crate::model::{CellId, Control, LayerKey};
use crate::observe::WrittenTiles;
use crate::query::{
    CoverageGrid, Dens, GridLayer, Orient, QueryEvent, coverage_density_items,
    pooled_density_items, select_tiles,
};
use crate::source::CellName;
use crate::tiles::{TileEntry, TileKey, decode_tile_within, loose_tile_bounds};

/// Cells along each side of a [`ScanCoverage`] grid.
pub const SCAN_SIDE: u32 = 64;
const SIDE: usize = SCAN_SIDE as usize;
/// `log2(SIDE)`: an extent of side `2^LOG2` has cells of one database unit.
const SIDE_LOG2: u32 = 6;
/// The largest extent, as a power of two: a bit under what fits in an `i64` with room to double.
const MAX_LOG2: u32 = 62;
/// Layers a cell keeps a grid for; later ones pool into a grid of their own with no key.
pub const MAX_LAYERS: usize = 64;
/// A cell published at all has at least this many shapes (boxes): a smaller one is cheap to
/// outline, and a hierarchy of small cells would take the share for little.
pub const MIN_SHAPES: u64 = 1_024;
/// A cell still being scanned is published again each time the source offset it has reached
/// passes the last publication by this much, at most.
pub const PUBLISH_STEP: u64 = 64 << 20;
/// The first publication of a cell being scanned, in source bytes after its first shapes; each
/// later one waits twice as long as the one before, up to `PUBLISH_STEP`.
const PUBLISH_FIRST: u64 = 1 << 20;
/// The share of the skeleton's budget that scan coverage and written tiles may take.
const SHARE_DIVISOR: u64 = 4;
/// A part larger than this is not read from a section file.
const READ_LIMIT: u64 = 1 << 30;

// ---------------------------------------------------------------------------------------
// What is published.
// ---------------------------------------------------------------------------------------

/// The coverage the build's scan gathered of one cell's shapes, a grid per layer over a square
/// extent. A cell's value is the share of the cell's area the layer's shape boxes cover, from 0
/// to 255 (measured by bounding box, so an upper bound for a polygon, and 0 only where nothing
/// is). Layers are ascending by key, then the pool. A repetition of many copies is spread over
/// its extent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScanCoverage {
    /// The extent the grid spans, in the cell's coordinates: a square whose side is a power of
    /// two, cut into `side` equal parts along each axis.
    pub bounds: Rect,
    /// Cells along each side: [`SCAN_SIDE`].
    pub side: u32,
    /// At most 64 layers by key (`MAX_LAYERS`), then a pool of the rest (`None`, drawn neutral) when
    /// there are more. Each grid is `side * side` values, row by row from `bounds.min`.
    pub layers: Vec<(Option<LayerKey>, Box<[u8]>)>,
    /// The cell has been scanned to its end: every shape is in.
    pub complete: bool,
}

/// A published [`ScanCoverage`] with the counts the walk needs.
#[derive(Debug)]
pub(super) struct ScanEntry {
    pub cov: ScanCoverage,
    /// Shape boxes counted into each layer, parallel to `cov.layers`.
    pub counts: Vec<u64>,
}

impl ScanEntry {
    /// What the entry is charged.
    pub fn bytes(&self) -> u64 {
        self.cov
            .layers
            .iter()
            .map(|(_, g)| (g.len() + size_of::<(Option<LayerKey>, Box<[u8]>)>() + 8) as u64)
            .sum::<u64>()
            + 192
    }
}

/// A tiled cell's directory as the build wrote it (see `WrittenTiles`).
#[derive(Debug)]
pub(super) struct WrittenCell {
    records: Vec<TileRecord>,
    summaries: Vec<TileSummaryRecord>,
    coverage: Vec<(u64, u32, u32)>,
    root: Point,
    log2_side: u8,
    leaf_level: u8,
}

impl WrittenCell {
    fn bytes(&self) -> u64 {
        (self.records.len() * size_of::<TileRecord>()
            + self.summaries.len() * size_of::<TileSummaryRecord>()
            + self.coverage.len() * size_of::<(u64, u32, u32)>()
            + size_of::<WrittenCell>()) as u64
    }

    fn sums(&self, record: &TileRecord) -> &[TileSummaryRecord] {
        let first = usize::try_from(record.summary_first.get()).unwrap_or(usize::MAX);
        let n = record.summary_count.get() as usize;
        self.summaries
            .get(first..first.saturating_add(n))
            .unwrap_or(&[])
    }
}

// ---------------------------------------------------------------------------------------
// Gathering coverage while a cell is scanned.
// ---------------------------------------------------------------------------------------

/// One layer's grid of covered shares, as the scan sums them.
struct Slot {
    key: Option<LayerKey>,
    share: Vec<f64>,
    count: u64,
}

/// The coverage of a cell being scanned: an extent `[origin, origin + 2^log2)` on each axis,
/// `SIDE` cells along it, so a cell is `2^(log2 - 6)` database units and boxes land in cells by
/// shifting.
pub(super) struct Accum {
    ox: i64,
    oy: i64,
    log2: u32,
    slots: Vec<Slot>,
    by_key: HashMap<LayerKey, usize>,
    pooled: Option<usize>,
    /// The union of the boxes so far.
    seen: Option<Rect>,
    boxes: u64,
    /// The boxes of a cell that has not reached `threshold` yet, and whether it has.
    pending: Vec<(LayerKey, Rect)>,
    started: bool,
    threshold: u64,
    /// The source offset of the first boxes, of the last publication, and when the next is due.
    first_at: u64,
    last_at: u64,
    next_at: u64,
    /// Bytes charged to the skeleton's live gauge for the grids.
    charged: u64,
    /// The share was spent, or the extent cannot grow: the cell keeps its outline.
    dead: bool,
}

/// What one grid takes while it is summed.
const SLOT_BYTES: u64 = (SIDE * SIDE * size_of::<f64>() + size_of::<Slot>()) as u64;

impl Accum {
    fn new() -> Accum {
        Accum {
            ox: 0,
            oy: 0,
            log2: SIDE_LOG2,
            slots: Vec::new(),
            by_key: HashMap::new(),
            pooled: None,
            seen: None,
            boxes: 0,
            pending: Vec::new(),
            started: false,
            threshold: MIN_SHAPES,
            first_at: 0,
            last_at: 0,
            next_at: 0,
            charged: 0,
            dead: false,
        }
    }

    #[cfg(test)]
    fn eager() -> Accum {
        Accum {
            threshold: 1,
            ..Accum::new()
        }
    }

    fn contains(&self, r: &Rect) -> bool {
        let side = 1i128 << self.log2;
        let (ox, oy) = (i128::from(self.ox), i128::from(self.oy));
        i128::from(r.min.x) >= ox
            && i128::from(r.min.y) >= oy
            && i128::from(r.max.x) <= ox + side
            && i128::from(r.max.y) <= oy + side
    }

    /// Doubles the extent towards the side a box fell off, folding each 2 x 2 cells into one.
    /// `false` when the extent cannot grow.
    fn double(&mut self, neg_x: bool, neg_y: bool) -> bool {
        if self.log2 >= MAX_LOG2 {
            return false;
        }
        let side = 1i64 << self.log2;
        let (Some(ox), Some(oy)) = (
            if neg_x {
                self.ox.checked_sub(side)
            } else {
                Some(self.ox)
            },
            if neg_y {
                self.oy.checked_sub(side)
            } else {
                Some(self.oy)
            },
        ) else {
            return false;
        };
        // The old grid sits in the half of the new one that the origin moved away from.
        let (fx, fy) = (usize::from(neg_x) * SIDE / 2, usize::from(neg_y) * SIDE / 2);
        for slot in &mut self.slots {
            let mut folded = vec![0.0f64; SIDE * SIDE];
            for (i, &v) in slot.share.iter().enumerate() {
                if v != 0.0 {
                    let (x, y) = (i % SIDE / 2 + fx, i / SIDE / 2 + fy);
                    folded[y * SIDE + x] += v * 0.25;
                }
            }
            slot.share = folded;
        }
        self.ox = ox;
        self.oy = oy;
        self.log2 += 1;
        true
    }

    /// Grows the extent until it holds `r`.
    fn fit(&mut self, r: &Rect) -> bool {
        while !self.contains(r) {
            let neg_x = i128::from(r.min.x) < i128::from(self.ox);
            let neg_y = i128::from(r.min.y) < i128::from(self.oy);
            if !self.double(neg_x, neg_y) {
                return false;
            }
        }
        true
    }

    /// The slot for `key`, made if there is room under `allow`; layers past `MAX_LAYERS` go to the
    /// pool.
    fn slot(&mut self, key: LayerKey, allow: &dyn Fn(u64) -> bool) -> Option<usize> {
        if let Some(&i) = self.by_key.get(&key) {
            return Some(i);
        }
        let (pool, k) = if self.by_key.len() >= MAX_LAYERS {
            (true, None)
        } else {
            (false, Some(key))
        };
        if pool && let Some(i) = self.pooled {
            return Some(i);
        }
        if !allow(SLOT_BYTES) {
            return None;
        }
        self.charged += SLOT_BYTES;
        self.slots.push(Slot {
            key: k,
            share: vec![0.0; SIDE * SIDE],
            count: 0,
        });
        let i = self.slots.len() - 1;
        if pool {
            self.pooled = Some(i);
        } else {
            self.by_key.insert(key, i);
        }
        Some(i)
    }

    /// Adds the boxes, in order. `allow(bytes)` says whether the skeleton's share has room for
    /// another grid. Until a cell has `threshold` boxes it keeps them (at most that many) and
    /// no grid: most cells of a hierarchy are small and never get one.
    fn add(&mut self, boxes: &[(LayerKey, Rect)], reached: u64, allow: &dyn Fn(u64) -> bool) {
        for (key, r) in boxes {
            if self.dead {
                return;
            }
            if self.boxes == 0 {
                self.first_at = reached;
                self.last_at = reached;
                self.next_at = reached.saturating_add(PUBLISH_FIRST);
            }
            self.boxes += 1;
            self.seen = Some(self.seen.map_or(*r, |s| s.union(r)));
            if !self.started {
                self.pending.push((*key, *r));
                if self.boxes < self.threshold {
                    continue;
                }
                // Enough for a cell worth a grid: the extent starts as the box of what is seen.
                self.started = true;
                let Some(seen) = self.seen else { continue };
                self.ox = seen.min.x.div_euclid(SIDE as i64) * SIDE as i64;
                self.oy = seen.min.y.div_euclid(SIDE as i64) * SIDE as i64;
                if !self.fit(&seen) {
                    self.dead = true;
                    return;
                }
                for (k, b) in std::mem::take(&mut self.pending) {
                    if !self.put(k, &b, allow) {
                        return;
                    }
                }
                continue;
            }
            if !self.put(*key, r, allow) {
                return;
            }
        }
    }

    /// Sums one box in; `false` (and the cell is dead) when it cannot be.
    fn put(&mut self, key: LayerKey, r: &Rect, allow: &dyn Fn(u64) -> bool) -> bool {
        if r.max.x <= r.min.x || r.max.y <= r.min.y {
            return true;
        }
        if !self.fit(r) {
            self.dead = true;
            return false;
        }
        let Some(i) = self.slot(key, allow) else {
            self.dead = true;
            return false;
        };
        self.slots[i].count += 1;
        self.sum(i, r);
        true
    }

    /// Adds the share of each cell that `r` covers to slot `i`.
    fn sum(&mut self, i: usize, r: &Rect) {
        let s = self.log2 - SIDE_LOG2;
        let (ox, oy) = (i128::from(self.ox), i128::from(self.oy));
        let (x0, x1) = (i128::from(r.min.x), i128::from(r.max.x));
        let (y0, y1) = (i128::from(r.min.y), i128::from(r.max.y));
        let last = SIDE as i128 - 1;
        let cell = |v: i128, o: i128| ((v - o) >> s).clamp(0, last) as usize;
        let (cx0, cx1) = (cell(x0, ox), cell(x1 - 1, ox));
        let (cy0, cy1) = (cell(y0, oy), cell(y1 - 1, oy));
        let area = (1u128 << (2 * s)) as f64;
        let share = &mut self.slots[i].share;
        if cx0 == cx1 && cy0 == cy1 {
            share[cy0 * SIDE + cx0] += ((x1 - x0) * (y1 - y0)) as f64 / area;
            return;
        }
        let overlap = |c: usize, o: i128, lo: i128, hi: i128| {
            let edge = o + ((c as i128) << s);
            ((edge + (1i128 << s)).min(hi) - edge.max(lo)).max(0)
        };
        for cy in cy0..=cy1 {
            let h = overlap(cy, oy, y0, y1);
            for cx in cx0..=cx1 {
                let w = overlap(cx, ox, x0, x1);
                share[cy * SIDE + cx] += (w * h) as f64 / area;
            }
        }
    }

    /// Whether the source offset `reached` has passed the next publication.
    fn due(&self, reached: u64) -> bool {
        !self.dead && self.started && reached >= self.next_at
    }

    /// Notes a publication at `reached` and schedules the next: twice as long after the first
    /// boxes as the last was, up to `PUBLISH_STEP`.
    fn published(&mut self, reached: u64) {
        let waited = reached.saturating_sub(self.first_at).max(PUBLISH_FIRST);
        self.last_at = reached;
        self.next_at = reached.saturating_add(waited.min(PUBLISH_STEP));
    }

    /// The grids as they stand.
    fn entry(&self, complete: bool) -> ScanEntry {
        let side = 1i128 << self.log2;
        let clamp = |v: i128| v.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64;
        let bounds = Rect {
            min: Point::new(self.ox, self.oy),
            max: Point::new(
                clamp(i128::from(self.ox) + side),
                clamp(i128::from(self.oy) + side),
            ),
        };
        let mut order: Vec<&Slot> = self.slots.iter().collect();
        // Ascending by key, the pool (no key) last.
        order.sort_by_key(|s| (s.key.is_none(), s.key));
        let quantise = |v: f64| -> u8 {
            if v <= 0.0 {
                0
            } else {
                ((v.min(1.0) * 255.0).round() as u8).max(1)
            }
        };
        ScanEntry {
            counts: order.iter().map(|s| s.count).collect(),
            cov: ScanCoverage {
                bounds,
                side: SCAN_SIDE,
                layers: order
                    .iter()
                    .map(|s| (s.key, s.share.iter().map(|&v| quantise(v)).collect()))
                    .collect(),
                complete,
            },
        }
    }
}

// ---------------------------------------------------------------------------------------
// The skeleton's registry.
// ---------------------------------------------------------------------------------------

/// A read handle on a section file, counted while it is open.
struct Handle {
    file: File,
    gauge: Arc<AtomicUsize>,
}

impl Handle {
    fn open(path: &PathBuf, gauge: &Arc<AtomicUsize>) -> io::Result<Handle> {
        let file = File::open(path)?;
        gauge.fetch_add(1, Ordering::SeqCst);
        Ok(Handle {
            file,
            gauge: gauge.clone(),
        })
    }

    fn read(&self, offset: u64, len: u64) -> io::Result<Vec<u8>> {
        if len > READ_LIMIT {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "a tile part is too big to read",
            ));
        }
        let mut buf = vec![0u8; len as usize];
        read_at(&self.file, &mut buf, offset)?;
        Ok(buf)
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        self.gauge.fetch_sub(1, Ordering::SeqCst);
    }
}

#[cfg(unix)]
fn read_at(file: &File, buf: &mut [u8], offset: u64) -> io::Result<()> {
    use std::os::unix::fs::FileExt;
    file.read_exact_at(buf, offset)
}

#[cfg(windows)]
fn read_at(file: &File, mut buf: &mut [u8], mut offset: u64) -> io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !buf.is_empty() {
        let n = file.seek_read(buf, offset)?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        buf = &mut buf[n..];
        offset += n as u64;
    }
    Ok(())
}

#[cfg(not(any(unix, windows)))]
fn read_at(_file: &File, _buf: &mut [u8], _offset: u64) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

/// The two section files written tiles are read from.
struct Sections {
    tile_path: PathBuf,
    coverage_path: PathBuf,
    tile: Handle,
    coverage: Handle,
}

/// What a skeleton keeps for progressive geometry besides what is in its snapshots.
#[derive(Default)]
pub(super) struct Progress {
    /// Cells being scanned, by name. A cell is scanned by one thread at a time.
    cells: Mutex<HashMap<String, Arc<Mutex<Accum>>>>,
    /// The section files, `None` before the first written cell and after `publishing`. A walk
    /// holds the read side while it reads a cell's parts; `publishing` takes the write side.
    sections: RwLock<Option<Sections>>,
    /// Set by `publishing`: reads end at the next part, and nothing more is opened.
    closing: AtomicBool,
    /// Section handles open now.
    handles: Arc<AtomicUsize>,
    /// Bytes of grids being summed now, across the scan workers.
    live: AtomicU64,
    /// Bytes of published coverage waiting for its cell to be in the snapshot.
    waiting: AtomicU64,
    /// The cells that have written tiles in the snapshot.
    written: Mutex<Vec<String>>,
}

impl Progress {
    pub fn open_handles(&self) -> usize {
        self.handles.load(Ordering::SeqCst)
    }

    /// Whether the section files are open.
    fn is_open(&self) -> bool {
        self.sections
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .is_some()
    }

    /// Reads `len` bytes at `at` of the tile data (`tile`) or coverage section file, holding the
    /// lock on the handles for that read alone. `None` when the files are closed (or closing).
    fn read(&self, tile: bool, at: u64, len: u64) -> io::Result<Option<Vec<u8>>> {
        let sections = self.sections.read().unwrap_or_else(PoisonError::into_inner);
        if self.closing.load(Ordering::SeqCst) {
            return Ok(None);
        }
        let Some(files) = sections.as_ref() else {
            return Ok(None);
        };
        let handle = if tile { &files.tile } else { &files.coverage };
        handle.read(at, len).map(Some)
    }

    /// Bytes of grids being summed now, and of coverage waiting to be put in the snapshot: heap
    /// the skeleton holds that its snapshot does not count.
    pub fn live_bytes(&self) -> u64 {
        self.live
            .load(Ordering::Relaxed)
            .saturating_add(self.waiting.load(Ordering::Relaxed))
    }

    /// Notes what the coverage waiting for its cell takes.
    pub fn set_waiting(&self, bytes: u64) {
        self.waiting.store(bytes, Ordering::Relaxed);
    }

    /// Bytes of grids being summed now (for tests).
    pub fn summing_bytes(&self) -> u64 {
        self.live.load(Ordering::Relaxed)
    }

    /// The cells that have written tiles in the snapshot.
    pub fn written_names(&self) -> &Mutex<Vec<String>> {
        &self.written
    }
}

/// What a batch of progressive changes hands to an edit (see `Inner::flush_observed`).
#[derive(Default)]
pub(super) struct Batch {
    /// Cells in the middle of a scan with the box of their shapes so far (sequential files).
    pub scanning: HashMap<String, Rect>,
    pub coverage: HashMap<String, Arc<ScanEntry>>,
    pub written: Vec<(String, Arc<WrittenCell>)>,
}

impl Batch {
    pub fn is_empty(&self) -> bool {
        self.scanning.is_empty() && self.coverage.is_empty() && self.written.is_empty()
    }
}

impl Inner {
    /// The most the coverage and written tiles of all cells may take.
    fn progressive_cap(&self) -> u64 {
        self.opts.memory_budget / SHARE_DIVISOR
    }

    /// Whether the share has room for `bytes` more grids being summed.
    fn room_for(&self, bytes: u64) -> bool {
        let held = self.snapshot().progressive_bytes;
        let live = self.progress.live.load(Ordering::Relaxed);
        held.saturating_add(live).saturating_add(bytes) <= self.progressive_cap()
    }

    /// Boxes of shapes of `cell`, read to `reached`. Sums them in; when the cell is due for
    /// publication, returns the entry (and the box of its shapes so far).
    pub(super) fn scan_boxes(
        &self,
        cell: &CellName,
        reached: u64,
        boxes: &[(LayerKey, Rect)],
    ) -> Option<(String, Arc<ScanEntry>, Option<Rect>)> {
        let name = super::shown_name(cell);
        let acc = {
            let mut cells = self
                .progress
                .cells
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            cells
                .entry(name.clone())
                .or_insert_with(|| Arc::new(Mutex::new(Accum::new())))
                .clone()
        };
        let mut a = acc.lock().unwrap_or_else(PoisonError::into_inner);
        let before = a.charged;
        a.add(boxes, reached, &|bytes| self.room_for(bytes));
        self.progress
            .live
            .fetch_add(a.charged - before, Ordering::Relaxed);
        if !a.due(reached) {
            return None;
        }
        a.published(reached);
        Some((name, Arc::new(a.entry(false)), a.seen))
    }

    /// The scan of `cell` is over: its grids stop being summed and, if it has enough shapes, are
    /// published as complete.
    pub(super) fn scan_end(
        &self,
        cell: &CellName,
    ) -> Option<(String, Arc<ScanEntry>, Option<Rect>)> {
        let name = super::shown_name(cell);
        let acc = self
            .progress
            .cells
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&name)?;
        let a = acc.lock().unwrap_or_else(PoisonError::into_inner);
        self.progress.live.fetch_sub(a.charged, Ordering::Relaxed);
        (!a.dead && a.started).then(|| (name, Arc::new(a.entry(true)), a.seen))
    }

    /// Opens the section files (once) and keeps the directory of a cell's tiles.
    pub(super) fn written_tiles(
        &self,
        cell: &str,
        tiles: &WrittenTiles<'_>,
    ) -> Option<(String, Arc<WrittenCell>)> {
        if self.progress.closing.load(Ordering::SeqCst) {
            return None;
        }
        // A directory that will not fit the share is not copied.
        let estimate = (std::mem::size_of_val(tiles.records)
            + std::mem::size_of_val(tiles.summaries)
            + std::mem::size_of_val(tiles.coverage)
            + size_of::<WrittenCell>()) as u64;
        if self.snapshot().progressive_bytes.saturating_add(estimate) > self.progressive_cap() {
            return None;
        }
        let same = |sections: &Option<Sections>| {
            sections.as_ref().is_some_and(|s| {
                s.tile_path == tiles.section && s.coverage_path == tiles.coverage_section
            })
        };
        let open = same(
            &self
                .progress
                .sections
                .read()
                .unwrap_or_else(PoisonError::into_inner),
        );
        if !open {
            let mut sections = self
                .progress
                .sections
                .write()
                .unwrap_or_else(PoisonError::into_inner);
            if self.progress.closing.load(Ordering::SeqCst) {
                return None;
            }
            if !same(&sections) {
                *sections = None;
                let tile_path = tiles.section.to_path_buf();
                let coverage_path = tiles.coverage_section.to_path_buf();
                let opened = Handle::open(&tile_path, &self.progress.handles).and_then(|tile| {
                    Handle::open(&coverage_path, &self.progress.handles).map(|coverage| Sections {
                        tile_path,
                        coverage_path,
                        tile,
                        coverage,
                    })
                });
                *sections = Some(opened.ok()?);
            }
        }
        Some((
            cell.to_string(),
            Arc::new(WrittenCell {
                records: tiles.records.to_vec(),
                summaries: tiles.summaries.to_vec(),
                coverage: tiles.coverage.to_vec(),
                root: tiles.root,
                log2_side: tiles.log2_side,
                leaf_level: tiles.leaf_level,
            }),
        ))
    }

    /// The build is about to move or delete its section files: reads in flight end, every
    /// handle is dropped, and the cells shown from written tiles go back to their other source.
    pub(super) fn close_sections(&self) {
        self.progress.closing.store(true, Ordering::SeqCst);
        // Waits for the walks that are reading a part; they look at `closing` before the next.
        let closed = self
            .progress
            .sections
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        drop(closed);
        let names = std::mem::take(
            &mut *self
                .progress
                .written
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        );
        if !names.is_empty() {
            self.edit(|e| e.clear_written(&names));
        }
        // The build is over (or failed): what its scan left half done goes, and the skeleton can
        // watch another build.
        let stale: Vec<_> = std::mem::take(
            &mut *self
                .progress
                .cells
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        )
        .into_values()
        .collect();
        for acc in stale {
            let a = acc.lock().unwrap_or_else(PoisonError::into_inner);
            self.progress.live.fetch_sub(a.charged, Ordering::Relaxed);
        }
        self.fit_cache();
        self.progress.closing.store(false, Ordering::SeqCst);
    }
}

impl SkeletonEdit {
    /// Puts what a batch of progressive changes holds in the snapshot; returns the coverage of
    /// cells the snapshot does not have (yet).
    pub(super) fn apply_progress(
        &mut self,
        batch: Batch,
        written_names: &Mutex<Vec<String>>,
    ) -> Vec<(String, Arc<ScanEntry>)> {
        let mut scanning: Vec<(String, Rect)> = batch.scanning.into_iter().collect();
        scanning.sort_by(|a, b| a.0.cmp(&b.0));
        if !scanning.is_empty() {
            let wanted: Vec<(String, bool)> =
                scanning.iter().map(|(n, _)| (n.clone(), true)).collect();
            let ids = self.define_many(&wanted);
            for ((_, shown), id) in scanning.iter().zip(ids) {
                let Some(id) = id else { continue };
                let wants = self.snap.cell(id).is_some_and(|c| {
                    !c.decoded && c.bbox_from != BoxSource::Property && c.bbox != Some(*shown)
                });
                if wants {
                    if let Some(c) = self.cell_mut(id) {
                        c.bbox = Some(*shown);
                        c.bbox_from = BoxSource::Decoded;
                    }
                    self.bump(id);
                }
            }
        }
        let mut coverage: Vec<(String, Arc<ScanEntry>)> = batch.coverage.into_iter().collect();
        coverage.sort_by(|a, b| a.0.cmp(&b.0));
        let mut left = Vec::new();
        for (name, entry) in coverage {
            match self.snap.by_name.get(&name).copied() {
                Some(id) => self.set_scan(id, entry),
                None => left.push((name, entry)),
            }
        }
        for (name, cell) in batch.written {
            if let Some(&id) = self.snap.by_name.get(&name)
                && self.set_written(id, Some(cell))
            {
                written_names
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(name);
            }
        }
        left
    }

    /// Whether `delta` more bytes of progressive data fit the share.
    fn progressive_fits(&self, old: u64, new: u64) -> bool {
        let held = self.snap.progressive_bytes.saturating_sub(old);
        held.saturating_add(new) <= self.snap.budget / SHARE_DIVISOR
            && self
                .snap
                .used
                .saturating_sub(old)
                .saturating_add(new)
                .saturating_add(self.copied)
                <= self.snap.budget
    }

    fn charge_progressive(&mut self, old: u64, new: u64) {
        self.snap.used = self.snap.used.saturating_sub(old).saturating_add(new);
        self.snap.progressive_bytes = self
            .snap
            .progressive_bytes
            .saturating_sub(old)
            .saturating_add(new);
    }

    /// Gives a cell the coverage of its scan, if the share has room, and moves its version.
    fn set_scan(&mut self, id: CellId, entry: Arc<ScanEntry>) {
        let Some(link) = self.snap.links(id) else {
            return;
        };
        let old = link.scan.as_ref().map_or(0, |e| e.bytes());
        let new = entry.bytes();
        if self.snap.cell(id).is_none_or(|c| c.ghost) || !self.progressive_fits(old, new) {
            return;
        }
        self.charge_progressive(old, new);
        if let Some(l) = self.links_mut(id) {
            l.scan = Some(entry);
        }
        self.bump_version(id);
    }

    /// Gives a cell its written tiles (or takes them away) and moves its version. `false` when
    /// the share has no room.
    fn set_written(&mut self, id: CellId, cell: Option<Arc<WrittenCell>>) -> bool {
        let Some(link) = self.snap.links(id) else {
            return false;
        };
        let old = link.written.as_ref().map_or(0, |w| w.bytes());
        let new = cell.as_ref().map_or(0, |w| w.bytes());
        if cell.is_some() && !self.progressive_fits(old, new) {
            return false;
        }
        self.charge_progressive(old, new);
        if let Some(l) = self.links_mut(id) {
            l.written = cell;
        }
        self.bump_version(id);
        true
    }

    /// Takes the written tiles from the named cells.
    fn clear_written(&mut self, names: &[String]) {
        for name in names {
            if let Some(&id) = self.snap.by_name.get(name) {
                self.set_written(id, None);
            }
        }
    }
}

impl super::SkeletonSnapshot {
    /// The coverage the build's scan has gathered of the cell's shapes, if any has been published
    /// (it moves the cell's [`version`](Self::version)).
    pub fn scan_coverage(&self, id: CellId) -> Option<&ScanCoverage> {
        self.links(id)?.scan.as_ref().map(|e| &e.cov)
    }

    /// Whether the cell's tiles, written by the build and not yet in an index, can be read.
    pub fn has_written_tiles(&self, id: CellId) -> bool {
        self.links(id).is_some_and(|l| l.written.is_some())
    }

    /// What scan coverage and written tiles take of the snapshot's budget.
    pub fn progressive_bytes(&self) -> u64 {
        self.progressive_bytes
    }
}

// ---------------------------------------------------------------------------------------
// Drawing them.
// ---------------------------------------------------------------------------------------

impl<'a> Preview<'a, '_> {
    /// The cell's coverage from the scan, or else its written tiles, drawn as the first of them
    /// there is. `true` when the cell has been drawn (possibly as nothing, for a region it is
    /// outside).
    pub(super) fn own_progressive(
        &mut self,
        cell: CellId,
        t: &Transform,
        cr: Option<&Rect>,
        er: Option<&Rect>,
    ) -> Result<bool, IndexError> {
        if self.own_written(cell, t, cr, er)? {
            return Ok(true);
        }
        self.own_scan(cell, t)
    }

    /// Draws a cell from the coverage its scan gathered: a [`CoverageGrid`] when `t` turns the
    /// grid by a multiple of a right angle, else densities.
    pub(super) fn own_scan(&mut self, cell: CellId, t: &Transform) -> Result<bool, IndexError> {
        let Some(entry) = self.snap.links(cell).and_then(|l| l.scan.clone()) else {
            return Ok(false);
        };
        let cov = &entry.cov;
        // The extent can be twice the cell and reach past the coordinate range where the cell
        // does not: then the cell is drawn from its outline, not failed.
        let Some(out) = t.apply_rect(&cov.bounds) else {
            return Ok(false);
        };
        if self.q.region.as_ref().is_some_and(|r| !out.intersects(r)) {
            return Ok(true);
        }
        let q = self.q;
        let wanted: Vec<usize> = (0..cov.layers.len())
            .filter(|&i| cov.layers[i].0.is_none_or(|k| q.layers.allows(k)))
            .collect();
        if wanted.is_empty() {
            return Ok(true);
        }
        if let Some(orient) = Orient::of(t) {
            let layers: Vec<GridLayer> = wanted
                .iter()
                .map(|&i| GridLayer {
                    key: cov.layers[i].0,
                    cells: cov.layers[i].1.clone(),
                    top: 255,
                    count: entry.counts[i],
                })
                .collect();
            self.send(QueryEvent::Coverage(vec![CoverageGrid {
                bbox: out,
                side: cov.side,
                orient,
                layers: layers.into(),
            }]));
            return Ok(true);
        }
        // A turn that is not a right angle: one density per covered square of 4 x 4 cells. The
        // pooled layer has no key to give a density, so it is left out.
        const POOL: usize = 4;
        let (lo, span) = (
            cov.bounds.min,
            cov.bounds.max.x.saturating_sub(cov.bounds.min.x),
        );
        let edge = |origin: i64, v: usize| {
            let at = i128::from(origin) + i128::from(span) * v as i128 / SIDE as i128;
            at.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64
        };
        let cell_rect = |x: usize, y: usize| Rect {
            min: Point::new(edge(lo.x, x), edge(lo.y, y)),
            max: Point::new(edge(lo.x, x + 1), edge(lo.y, y + 1)),
        };
        let mut layers = wanted.iter().filter_map(|&li| {
            let (key, grid) = &cov.layers[li];
            key.map(|k| Ok((k, entry.counts[li], &grid[..])))
        });
        let mut found = Vec::new();
        pooled_density_items(q, &mut layers, SIDE, &cell_rect, t, POOL, &mut |d| {
            found.push(d)
        })?;
        self.dens.append(&mut found);
        if self.dens.len() >= self.opts.batch_shapes.max(1) {
            let v = std::mem::take(&mut self.dens);
            self.send(QueryEvent::Densities(v));
        }
        Ok(true)
    }

    /// Draws a cell from its written tiles, read out of the section files as a query of the
    /// index would read its tile parts. `false` when the cell has none, or they cannot be read
    /// (the build is publishing): the cell is drawn from something else. A walk ended by
    /// `publishing` part way through is cancelled.
    pub(super) fn own_written(
        &mut self,
        cell: CellId,
        t: &Transform,
        cr: Option<&Rect>,
        er: Option<&Rect>,
    ) -> Result<bool, IndexError> {
        let Some(written) = self.snap.links(cell).and_then(|l| l.written.clone()) else {
            return Ok(false);
        };
        let Some(dec) = self.dec else {
            return Ok(false);
        };
        // The lock is held only while a part's bytes are read (see `Progress::read`), never while
        // the sink is called, so a sink that blocks cannot hold up `publishing`.
        if dec.progress.closing.load(Ordering::SeqCst) || !dec.progress.is_open() {
            return Ok(false);
        }
        let min_feature = self.q.min_feature;
        let picked = select_tiles(
            &written.records,
            written.root,
            written.log2_side,
            written.leaf_level,
            cr,
        );
        let same = |a: &TileRecord, b: &TileRecord| {
            (a.level, a.tx.get(), a.ty.get()) == (b.level, b.tx.get(), b.ty.get())
        };
        let mut at = 0;
        while at < picked.len() {
            let mut end = at + 1;
            while end < picked.len() && same(picked[at].1, picked[end].1) {
                end += 1;
            }
            let group = &picked[at..end];
            self.written_group(cell, &written, group, dec, t, (cr, er), min_feature)?;
            if self.stopped {
                return Ok(true);
            }
            at = end;
        }
        self.flush_shapes();
        Ok(true)
    }

    /// The parts of one tile of a written cell, as the index's walk draws them (without texts).
    #[allow(clippy::too_many_arguments)]
    fn written_group(
        &mut self,
        cell: CellId,
        written: &WrittenCell,
        parts: &[(usize, &TileRecord)],
        dec: &Arc<Inner>,
        t: &Transform,
        (cr, er): (Option<&Rect>, Option<&Rect>),
        min_feature: u64,
    ) -> Result<(), IndexError> {
        let q = self.q;
        let first = parts[0].1;
        let key = TileKey {
            level: first.level,
            tx: first.tx.get(),
            ty: first.ty.get(),
        };
        let px = f64::from(self.opts.lod_tile_px);
        let side = 2f64.powi(i32::from(written.log2_side.saturating_sub(first.level)))
            * t.magnification.abs();
        let reach = min_feature as f64;
        let small = min_feature > 0 && first.level >= 1 && side < px.max(1.0) * reach;
        let grid = 2.0 * side / COVERAGE_GRID as f64;
        let by_grid = min_feature > 0 && px > 0.0 && !small && grid <= px * reach;
        let pool = [8usize, 4, 2]
            .into_iter()
            .find(|&f| grid * f as f64 <= px * reach)
            .unwrap_or(1);
        let loose = loose_tile_bounds(written.root, written.log2_side, key);
        let fixed = (min_feature > 0)
            .then(|| {
                let out = t.apply_rect(&loose)?;
                q.region.map_or(Some(out), |r| out.intersection(&r))
            })
            .flatten();
        let mut dens = Dens::sorted(fixed, self.density_pitch(min_feature), q.region.as_ref());
        let scale = t.magnification * t.magnification;
        for &(n, part) in parts {
            if dec.progress.closing.load(Ordering::SeqCst) {
                // `publishing`: the files are going. The answer is incomplete.
                self.stop();
                self.stats.cancelled = true;
                return Ok(());
            }
            if self.check_cancel() {
                return Ok(());
            }
            let sums = written.sums(part);
            if !q.layers.allows_any(sums.iter().map(|s| LayerKey {
                layer: s.layer.get(),
                datatype: s.datatype.get(),
            })) {
                continue;
            }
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
                continue;
            }
            // A part too big to hold within what a query may take is drawn from its stored
            // coverage, if it has any, whatever the level of detail.
            let too_big = part.footprint() > MAX_RECORD_FOOTPRINT;
            if (by_grid || too_big)
                && let Some(&(at, len, crc)) = written.coverage.get(n)
                && len > 0
            {
                let Some(blob) = dec
                    .progress
                    .read(false, at, u64::from(len))
                    .map_err(IndexError::Io)?
                else {
                    self.stop();
                    self.stats.cancelled = true;
                    return Ok(());
                };
                let grids = coverage::decode(&blob, sums.len() as u32, crc)?;
                let bounds = coverage::grid_bounds(&loose);
                let mut found = Vec::new();
                coverage_density_items(q, &grids, sums, &bounds, t, pool, &mut |d| found.push(d))?;
                self.dens.append(&mut found);
                self.stats.tiles_from_coverage += 1;
                continue;
            }
            if too_big {
                continue;
            }
            let Some(data) = dec
                .progress
                .read(true, part.data_offset.get(), u64::from(part.data_len.get()))
                .map_err(IndexError::Io)?
            else {
                self.stop();
                self.stats.cancelled = true;
                return Ok(());
            };
            self.stats.tiles_read += 1;
            self.stats.tile_bytes += u64::from(part.raw_len.get());
            // What a query is sized for: a part's footprint is within `MAX_RECORD_FOOTPRINT`.
            let budget = MAX_RECORD_FOOTPRINT.min(self.opts.block_bytes);
            let mut failure: Option<IndexError> = None;
            decode_tile_within(
                &data,
                part.raw_len.get(),
                part.crc32.get(),
                budget,
                &|_| Ok(String::new()),
                &mut |e| {
                    let r = match e {
                        TileEntry::Shape(s) => {
                            self.shape(s, t, (cr, er), min_feature, &mut dens, cell)
                        }
                        TileEntry::Text(_) => Ok(()),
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
            if let Some(e) = failure {
                return Err(e);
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
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: LayerKey = LayerKey {
        layer: 1,
        datatype: 0,
    };

    fn rect(x: i64, y: i64, w: i64, h: i64) -> Rect {
        Rect {
            min: Point::new(x, y),
            max: Point::new(x + w, y + h),
        }
    }

    fn room(_: u64) -> bool {
        true
    }

    /// The sum over a grid of `share * cell area`: the covered area, whatever the extent.
    fn area(a: &Accum, slot: usize) -> f64 {
        let cell = (1u128 << (2 * (a.log2 - SIDE_LOG2))) as f64;
        a.slots[slot].share.iter().sum::<f64>() * cell
    }

    #[test]
    fn the_extent_grows_to_hold_every_box_and_the_area_is_kept() {
        let mut a = Accum::eager();
        let boxes = [
            (A, rect(1_000, 1_000, 10, 10)),
            (A, rect(-5_000, 200, 7, 7)),
            (A, rect(300_000, -90_000, 100, 40)),
            (A, rect(40, 40, 3, 3)),
        ];
        let mut want = 0.0;
        for (_, r) in &boxes {
            want += r.area() as f64;
        }
        a.add(&boxes, 0, &room);
        assert!(!a.dead);
        for (_, r) in &boxes {
            assert!(a.contains(r), "{r:?} in {} at ({}, {})", a.log2, a.ox, a.oy);
        }
        assert!((area(&a, 0) - want).abs() / want < 1e-9);
        assert_eq!(a.slots[0].count, 4);
        // A power of two, with grid cells of whole units.
        assert!(a.log2 >= SIDE_LOG2 && a.log2 <= MAX_LOG2);
    }

    #[test]
    fn folding_keeps_where_things_are() {
        // A box in one quarter of the first extent is still in the same place after growth.
        let mut a = Accum::eager();
        a.add(&[(A, rect(0, 0, 4, 4))], 0, &room);
        assert_eq!(a.log2, SIDE_LOG2);
        a.add(&[(A, rect(1_000_000, 1_000_000, 4, 4))], 0, &room);
        let entry = a.entry(true);
        let (bounds, grid) = (entry.cov.bounds, &entry.cov.layers[0].1);
        let side = (bounds.max.x - bounds.min.x) as f64;
        let cell = side / SIDE as f64;
        let at = |x: i64, y: i64| {
            let cx = ((x - bounds.min.x) as f64 / cell) as usize;
            let cy = ((y - bounds.min.y) as f64 / cell) as usize;
            grid[cy * SIDE + cx]
        };
        assert!(at(1, 1) > 0, "the first box is still where it was");
        assert!(at(1_000_001, 1_000_001) > 0);
        assert_eq!(at(500_000, 500_000), 0);
        // Each is a share of a cell much bigger than the box, but never 0.
        assert!(at(1, 1) >= 1);
    }

    #[test]
    fn layers_past_the_limit_pool_and_come_out_in_order() {
        let mut a = Accum::eager();
        let boxes: Vec<(LayerKey, Rect)> = (0..100u64)
            .rev()
            .map(|l| {
                (
                    LayerKey {
                        layer: l,
                        datatype: 0,
                    },
                    rect(l as i64 * 10, 0, 5, 5),
                )
            })
            .collect();
        a.add(&boxes, 0, &room);
        let e = a.entry(false);
        assert_eq!(e.cov.layers.len(), MAX_LAYERS + 1);
        let keys: Vec<Option<LayerKey>> = e.cov.layers.iter().map(|l| l.0).collect();
        assert_eq!(keys.last(), Some(&None), "the pool is last and has no key");
        let named: Vec<LayerKey> = keys.iter().flatten().copied().collect();
        assert!(named.windows(2).all(|w| w[0] < w[1]), "ascending by key");
        // The first 64 seen (layers 99 down to 36) keep their grids; the 36 others pool.
        assert_eq!(named.first().map(|k| k.layer), Some(36));
        assert_eq!(e.counts.iter().sum::<u64>(), 100);
        assert_eq!(*e.counts.last().unwrap(), 36);
    }

    #[test]
    fn a_spent_share_ends_the_cell_and_a_coordinate_at_the_limit_cannot_panic() {
        let mut a = Accum::eager();
        a.add(&[(A, rect(0, 0, 4, 4))], 0, &|_| false);
        assert!(a.dead, "no room for a grid");
        let mut b = Accum::eager();
        b.add(
            &[
                (A, rect(0, 0, 4, 4)),
                (A, rect(i64::MAX - 10, i64::MAX - 10, 5, 5)),
            ],
            0,
            &room,
        );
        // Either held or given up; the extent never passes 2^62 and nothing panics.
        assert!(b.log2 <= MAX_LOG2);
        let c = Accum::eager();
        let _ = c.entry(true);
        let mut d = Accum::eager();
        d.add(&[(A, rect(i64::MIN, i64::MIN, 5, 5))], 0, &room);
        let _ = d.entry(true);
    }

    #[test]
    fn publication_waits_for_enough_shapes_and_then_for_more_of_the_source() {
        let mut a = Accum::new();
        let few: Vec<(LayerKey, Rect)> = (0..10).map(|k| (A, rect(k, 0, 1, 1))).collect();
        a.add(&few, 100, &room);
        assert!(!a.due(100 + PUBLISH_FIRST * 2), "too few shapes");
        let many: Vec<(LayerKey, Rect)> = (0..MIN_SHAPES as i64)
            .map(|k| (A, rect(k, 0, 1, 1)))
            .collect();
        a.add(&many, 100, &room);
        assert!(!a.due(100 + PUBLISH_FIRST - 1));
        assert!(a.due(100 + PUBLISH_FIRST));
        a.published(100 + PUBLISH_FIRST);
        // The offsets doubling from the first boxes: 1, 2, 4, 8 ... MiB after them.
        assert!(!a.due(100 + 2 * PUBLISH_FIRST - 1));
        assert!(a.due(100 + 2 * PUBLISH_FIRST));
        a.published(100 + 2 * PUBLISH_FIRST);
        assert!(!a.due(100 + 4 * PUBLISH_FIRST - 1));
        assert!(a.due(100 + 4 * PUBLISH_FIRST));
        a.published(100 + 4 * PUBLISH_FIRST);
        // Then no more than a step apart.
        let mut at = 0;
        for _ in 0..20 {
            at = a.next_at;
            a.published(at);
        }
        assert_eq!(a.next_at - at, PUBLISH_STEP, "at most every step");
    }

    #[test]
    fn a_covered_cell_is_never_0_and_never_over_255() {
        let mut a = Accum::eager();
        // One unit of a cell of 2^40 units, and three layers' worth of overlapping huge boxes.
        a.add(
            &[(A, rect(0, 0, 1, 1)), (A, rect(0, 0, 1 << 40, 1 << 40))],
            0,
            &room,
        );
        a.add(&[(A, rect(0, 0, 1 << 40, 1 << 40))], 0, &room);
        let e = a.entry(true);
        let grid = &e.cov.layers[0].1;
        assert!(grid.contains(&255));
        assert!(grid.iter().all(|&v| v == 0 || v >= 1));
        let mut tiny = Accum::eager();
        tiny.add(
            &[(A, rect(0, 0, 1, 1)), (A, rect(1 << 40, 1 << 40, 1, 1))],
            0,
            &room,
        );
        let t = tiny.entry(true);
        assert!(
            t.cov.layers[0]
                .1
                .iter()
                .filter(|&&v| v > 0)
                .all(|&v| v == 1)
        );
    }

    #[test]
    fn a_degenerate_box_adds_nothing_but_is_seen() {
        let mut a = Accum::eager();
        a.add(&[(A, rect(5, 5, 0, 3)), (A, rect(9, 9, 2, 0))], 0, &room);
        assert_eq!(a.boxes, 2);
        assert!(a.slots.is_empty());
        assert!(a.seen.is_some());
    }

    #[test]
    fn a_small_cell_gets_no_grid_and_a_big_one_gets_it_with_everything_it_saw() {
        let mut a = Accum::new();
        let some: Vec<(LayerKey, Rect)> = (0..500).map(|k| (A, rect(k * 10, k, 5, 5))).collect();
        a.add(&some, 0, &room);
        assert!(a.slots.is_empty() && !a.started, "no grid yet");
        assert_eq!(a.charged, 0);
        assert!(a.pending.len() <= MIN_SHAPES as usize);
        let more: Vec<(LayerKey, Rect)> =
            (500..1_100).map(|k| (A, rect(k * 10, k, 5, 5))).collect();
        a.add(&more, 0, &room);
        assert!(a.started && a.pending.is_empty());
        assert_eq!(a.slots[0].count, 1_100);
        let seen = a.seen.unwrap();
        assert!(a.contains(&seen));
        // The extent was started from what was seen, not doubled up from 64 units a box at a time.
        assert!(a.log2 <= 15, "{}", a.log2);
    }
}
