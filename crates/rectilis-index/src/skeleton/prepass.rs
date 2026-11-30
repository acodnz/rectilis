// SPDX-License-Identifier: MIT OR Apache-2.0
//! Content for a skeleton: cells decoded in parallel before anyone asks, and visible cells decoded
//! when a query needs them.
//!
//! Only strict OASIS (a cell is entered at its `S_CELL_OFFSET`) and GDSII (a cell is entered by
//! the span the one sequential scan of record headers found) are decoded this way. Non-strict and
//! gzip-wrapped OASIS is never split or read in segments (the patent boundary in
//! `CONTRIBUTING.md`): for such a skeleton [`Skeleton::prepass`] returns at once and a request
//! does nothing.
//!
//! - **Prepass.** Cells are decoded smallest first, ties by offset, on a thread pool of the
//!   skeleton's own, in batches. A batch is decoded outside any lock; its results are landed in
//!   the snapshot with one edit.
//! - **On demand.** A walk that meets a visible cell with no content asks for it. Decodes take a
//!   single permit: the walk that gets it decodes the cell at once and lands it; one that does
//!   not queues the cell (first in, first out, no duplicates, at most [`MAX_PENDING`], the oldest
//!   dropped first) and a worker of the pool drains the queue, one decode at a time, when the
//!   permit is free. Either way the cell's version moves when the decode lands, so an answer
//!   built from the old version fails `unchanged` and is built again.
//! - **Charge.** A decode is charged as it grows, at its real size (the records, and the room its
//!   lists have reserved). Past the limit it is dropped: a prepass decode is skipped, a decode on
//!   demand marks the cell too big, and the cell stays an outline for good.

use std::collections::{BTreeSet, HashSet, VecDeque};
use std::ops::Range;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use rayon::prelude::*;
use rectilis_geom::{Point, Rect};

use super::{Inner, Skeleton, SkeletonBuilder, SkeletonKind, SkeletonSnapshot, cell_cost};
use crate::error::IndexError;
use crate::model::{CancelFlag, CellId, Geometry, LayerKey, Placement, Rep, Shape, rep_bbox};
use crate::query::rep_bytes;
use crate::source::{CellName, InstanceRaw, Source, SourceEvent, TextRaw};

/// Heap bytes a decode holds at its peak for each byte of its source, rounded up from a
/// measurement: `decode_budget_factor_is_measured` in `tests/skeleton_prepass.rs` decodes one
/// cell of 1 to 64 MiB of uncompressed source under a counting allocator and takes the slope of
/// the peak live heap against the size of the cell. The slopes (identical at every size to two
/// places) are 30.2 for rectangles, 49.2 for triangles, 24.2 for texts (all strict OASIS) and 1.88
/// for five-point boundaries (GDSII, which is eight bytes a point). This is the largest, rounded
/// up. A cell in CBLOCKs is smaller in the file than its records, so the figure does not bound its
/// decode: the charge made as a decode grows does (see the module notes).
///
/// The effective size of a cell decoded on demand is `on_demand_peak` divided by this, so a
/// decode of an uncompressed cell never takes more than `on_demand_peak` at its peak.
pub const DECODE_BYTES_PER_SOURCE_BYTE: u64 = 50;

/// The most cells waiting for a decode on demand.
pub const MAX_PENDING: usize = 4_096;

/// Cells a batch of the prepass decodes at most.
const BATCH_CELLS: usize = 1_024;
/// The least a decode of the prepass is given: a cell of a few bytes still has lists to reserve.
const MIN_DECODE_LIMIT: u64 = 16 << 10;
/// The least room a batch of the prepass is worth decoding for.
const MIN_BATCH_ROOM: u64 = 64 << 10;

/// Progress of [`Skeleton::prepass`], reported after each batch.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PrepassProgress {
    /// Cells decoded so far by this prepass.
    pub decoded: u32,
    /// Cells it will not decode: too big, past `total_bytes`, or failed.
    pub skipped: u32,
    /// Cells the file defines (ghosts are not counted).
    pub total: u32,
    /// Source bytes of the cells decoded so far.
    pub bytes: u64,
}

/// What a decode found of a cell besides the content kept in the cache.
pub(super) struct Found {
    pub own: Option<Rect>,
    pub records: u32,
    /// What the decode is charged: the size of the content.
    pub bytes: u64,
    pub layers: Vec<LayerKey>,
}

/// A cell's own shapes and texts, as the cache keeps them.
pub(super) struct Content {
    pub shapes: Vec<Shape>,
    pub texts: Vec<TextRaw>,
    pub bytes: u64,
}

pub(super) struct Decoded {
    content: Content,
    instances: Vec<InstanceRaw>,
    found: Found,
}

pub(super) enum Outcome {
    Done(Decoded),
    /// Over the limit it was given, or its coordinates overflow, or it is malformed.
    Dropped,
    Cancelled,
}

fn shape_heap(s: &Shape) -> u64 {
    (match &s.geometry {
        Geometry::Rect(_) => 0,
        Geometry::Polygon(p) => p.len() * size_of::<Point>(),
    }) as u64
        + rep_bytes(&s.rep)
}

fn text_heap(t: &TextRaw) -> u64 {
    (match &t.string {
        CellName::Name(s) => s.len(),
        CellName::Number(_) => 0,
    }) as u64
        + rep_bytes(&t.rep)
}

fn instance_heap(i: &InstanceRaw) -> u64 {
    (match &i.child {
        CellName::Name(s) => s.len(),
        CellName::Number(_) => 0,
    }) as u64
        + rep_bytes(&i.rep)
}

#[derive(Default)]
struct Collector {
    shapes: Vec<Shape>,
    texts: Vec<TextRaw>,
    instances: Vec<InstanceRaw>,
    /// The memory the shapes and texts hold besides the lists themselves, and the same for the
    /// instances.
    heap: u64,
    instance_heap: u64,
    own: Option<Rect>,
    layers: BTreeSet<LayerKey>,
    over: bool,
    cancelled: bool,
}

impl Collector {
    /// What the decode holds now: its records and the room its lists have reserved.
    fn charged(&self) -> u64 {
        self.content_bytes()
            + self.instance_heap
            + (self.instances.capacity() * size_of::<InstanceRaw>()) as u64
    }

    /// What the shapes and texts hold, as the cache is charged for them.
    fn content_bytes(&self) -> u64 {
        self.heap
            + (self.shapes.capacity() * size_of::<Shape>()
                + self.texts.capacity() * size_of::<TextRaw>()) as u64
    }

    fn grow(&mut self, r: Rect) {
        self.own = Some(self.own.map_or(r, |o| o.union(&r)));
    }

    fn event(
        &mut self,
        ev: SourceEvent,
        limit: u64,
        cancel: Option<&CancelFlag>,
    ) -> Result<(), IndexError> {
        let stop = || IndexError::BudgetExceeded {
            what: "preview decode",
        };
        match ev {
            SourceEvent::Shape(s) => {
                let Some(r) = rep_bbox(&s.geometry.bbox(), s.rep.as_ref()) else {
                    self.over = true;
                    return Err(stop());
                };
                self.grow(r);
                self.layers.insert(s.key);
                self.heap += shape_heap(&s);
                self.shapes.push(s);
            }
            SourceEvent::Text(t) => {
                let at = Rect {
                    min: t.at,
                    max: t.at,
                };
                let Some(r) = rep_bbox(&at, t.rep.as_ref()) else {
                    self.over = true;
                    return Err(stop());
                };
                self.grow(r);
                self.layers.insert(t.key);
                self.heap += text_heap(&t);
                self.texts.push(t);
            }
            SourceEvent::Instance(i) => {
                self.instance_heap += instance_heap(&i);
                self.instances.push(i);
            }
            SourceEvent::CellStart { .. }
            | SourceEvent::CellEnd { .. }
            | SourceEvent::Properties { .. } => {}
        }
        if self.charged() > limit {
            self.over = true;
            return Err(stop());
        }
        if cancel.is_some_and(CancelFlag::is_cancelled) {
            self.cancelled = true;
            return Err(stop());
        }
        Ok(())
    }
}

/// Reads one cell of `src` at `range`, charging it as it grows against `limit`. Never panics on
/// hostile input: whatever goes wrong is `Dropped`.
pub(super) fn decode_cell(
    src: &Source<'_>,
    name: &str,
    range: Range<u64>,
    limit: u64,
    cancel: Option<&CancelFlag>,
) -> Outcome {
    let mut c = Collector::default();
    let read = catch_unwind(AssertUnwindSafe(|| {
        src.read_cell_untabled(name, range, &mut |ev| c.event(ev, limit, cancel))
    }));
    match read {
        Ok(Ok(_)) => {}
        Ok(Err(_)) if c.cancelled => return Outcome::Cancelled,
        Ok(Err(_)) | Err(_) => return Outcome::Dropped,
    }
    c.shapes.shrink_to_fit();
    c.texts.shrink_to_fit();
    c.instances.shrink_to_fit();
    let bytes = c.charged();
    if bytes > limit {
        return Outcome::Dropped;
    }
    let content_bytes = c.content_bytes();
    let records = u32::try_from(c.shapes.len() + c.texts.len()).unwrap_or(u32::MAX);
    Outcome::Done(Decoded {
        found: Found {
            own: c.own,
            records,
            bytes,
            layers: c.layers.into_iter().collect(),
        },
        content: Content {
            shapes: c.shapes,
            texts: c.texts,
            bytes: content_bytes,
        },
        instances: c.instances,
    })
}

/// What decoding on demand needs between calls.
#[derive(Default)]
pub(super) struct DecodeState {
    /// The one permit to decode on demand.
    busy: AtomicBool,
    /// A drain of the queue is scheduled or running.
    kicked: AtomicBool,
    queue: Mutex<VecDeque<CellId>>,
    too_big: Mutex<HashSet<u32>>,
    /// Cells whose shapes were decoded again after leaving the cache: once each, so that a view
    /// of more cells than the cache holds settles and does not decode for ever.
    redecoded: Mutex<HashSet<u32>>,
    /// What the batch of the prepass being decoded may take, held against the cache's room.
    inflight: AtomicU64,
    /// Decodes on demand in progress now, and the most there have been at once.
    live: AtomicU64,
    peak: AtomicU64,
    pool: Mutex<Option<Arc<rayon::ThreadPool>>>,
}

/// The right to decode one cell on demand. Released on drop, which hands the queue to a worker.
pub(super) struct Permit(Arc<Inner>);

impl Drop for Permit {
    fn drop(&mut self) {
        let d = &self.0.decode;
        d.live.fetch_sub(1, Ordering::SeqCst);
        d.busy.store(false, Ordering::SeqCst);
        if !d
            .queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_empty()
        {
            self.0.kick();
        }
    }
}

impl Inner {
    /// The largest cell, in source bytes, a decode on demand may take: what the options allow,
    /// and what `on_demand_peak` holds at [`DECODE_BYTES_PER_SOURCE_BYTE`].
    pub(super) fn effective_on_demand_bytes(&self) -> u64 {
        self.opts
            .on_demand_bytes
            .min(self.opts.on_demand_peak / DECODE_BYTES_PER_SOURCE_BYTE)
    }

    pub(super) fn is_too_big(&self, id: CellId) -> bool {
        self.decode
            .too_big
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(&id.0)
    }

    fn mark_too_big(&self, id: CellId) {
        self.decode
            .too_big
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(id.0);
    }

    fn queue(&self) -> std::sync::MutexGuard<'_, VecDeque<CellId>> {
        self.decode
            .queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn pool(&self) -> Result<Arc<rayon::ThreadPool>, IndexError> {
        let mut g = self
            .decode
            .pool
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(p) = g.as_ref() {
            return Ok(p.clone());
        }
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(self.opts.threads.max(1))
            .thread_name(|i| format!("rectilis-skeleton-{i}"))
            .build()
            .map_err(|e| IndexError::Unsupported(format!("cannot start preview workers: {e}")))?;
        let pool = Arc::new(pool);
        *g = Some(pool.clone());
        Ok(pool)
    }

    fn try_permit(self: &Arc<Self>) -> Option<Permit> {
        let d = &self.decode;
        d.busy
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .ok()?;
        let live = d.live.fetch_add(1, Ordering::SeqCst) + 1;
        d.peak.fetch_max(live, Ordering::SeqCst);
        Some(Permit(self.clone()))
    }

    /// Asks for the content of `id`, which a walk of `snap` met and found without any (it is not
    /// decoded, or its shapes have left the cache). Does nothing for a cell that cannot be
    /// decoded this way. See the module notes for what happens next.
    pub(super) fn request(self: &Arc<Self>, snap: &SkeletonSnapshot, id: CellId) {
        if !matches!(self.kind, SkeletonKind::Strict | SkeletonKind::Gds) {
            return;
        }
        let Some(cell) = snap.cell(id) else { return };
        let Some(range) = cell.source_range.clone().filter(|_| !cell.ghost) else {
            return;
        };
        let len = range.end.saturating_sub(range.start);
        if len > self.opts.on_demand_bytes || self.is_too_big(id) {
            return;
        }
        if cell.decoded {
            // The snapshot the walk had may be older than the cell's shapes in the cache.
            let cur = self.snapshot();
            if self
                .cache
                .get::<Content>(cur.identity(), id, cur.content_version(id))
                .is_some()
            {
                return;
            }
            // Decoded again once it has landed that way: if its shapes left the cache again,
            // they are not read a third time. (A request while the decode is queued or running
            // is not over budget; the queue holds the cell once.)
            if self
                .decode
                .redecoded
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .contains(&id.0)
            {
                self.mark_too_big(id);
                return;
            }
        }
        if len > self.effective_on_demand_bytes() {
            // It would pass `on_demand_peak` when decoded: dropped without being read.
            self.mark_too_big(id);
            return;
        }
        match self.try_permit() {
            Some(permit) => self.decode_on_demand(id, &cell.name, range, &permit),
            None => {
                if enqueue(&mut self.queue(), id) {
                    self.kick();
                }
            }
        }
    }

    /// Decodes `id` under `_permit` and lands it. A decode that is dropped marks the cell too big.
    fn decode_on_demand(
        self: &Arc<Self>,
        id: CellId,
        name: &str,
        range: Range<u64>,
        _permit: &Permit,
    ) {
        let outcome = match self.source() {
            Ok(src) => decode_cell(&src, name, range, self.opts.on_demand_peak, None),
            Err(_) => Outcome::Dropped,
        };
        match outcome {
            Outcome::Done(d) => self.land(vec![(id, d)]),
            Outcome::Dropped => self.mark_too_big(id),
            Outcome::Cancelled => {}
        }
    }

    /// Schedules a worker of the pool to drain the queue, unless one is already scheduled.
    fn kick(self: &Arc<Self>) {
        if self.decode.kicked.swap(true, Ordering::SeqCst) {
            return;
        }
        match self.pool() {
            Ok(pool) => {
                let me = self.clone();
                pool.spawn(move || me.drain());
            }
            Err(_) => self.decode.kicked.store(false, Ordering::SeqCst),
        }
    }

    /// Runs on a worker: decodes the queued cells in request order, one at a time, while the
    /// permit is free.
    fn drain(self: &Arc<Self>) {
        loop {
            let Some(permit) = self.try_permit() else {
                // Whoever holds the permit hands the queue on when it lets go.
                break;
            };
            let Some(id) = self.queue().pop_front() else {
                break;
            };
            let snap = self.snapshot();
            let Some(cell) = snap.cell(id) else { continue };
            let has_content = cell.decoded
                && self
                    .cache
                    .get::<Content>(snap.identity(), id, snap.content_version(id))
                    .is_some();
            let Some(range) = cell.source_range.clone() else {
                continue;
            };
            if has_content || cell.ghost || self.is_too_big(id) {
                continue;
            }
            self.decode_on_demand(id, &cell.name, range, &permit);
        }
        self.decode.kicked.store(false, Ordering::SeqCst);
        // A request that came in after the last look at the queue: if the permit is held, its
        // holder will hand the queue on.
        if !self.queue().is_empty() && !self.decode.busy.load(Ordering::SeqCst) {
            self.kick();
        }
    }

    /// Records decoded cells in the snapshot with one edit, and keeps their content in the cache.
    /// A cell whose content does not fit the cache is decoded as far as the snapshot goes and is
    /// marked too big, so it is not read again for its shapes.
    pub(super) fn land(&self, batch: Vec<(CellId, Decoded)>) {
        if batch.is_empty() {
            return;
        }
        let snap = self.snapshot();
        let identity = snap.identity();
        let mut refused: Vec<CellId> = Vec::new();
        self.edit(|edit| {
            for (id, d) in batch {
                if snap.cell(id).is_some_and(|c| c.decoded) {
                    // A cell decoded before whose shapes are back: its placements stand.
                    self.decode
                        .redecoded
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .insert(id.0);
                    let bytes = d.content.bytes;
                    let content = edit.bump_content(id, d.found.bytes);
                    if !self
                        .cache
                        .insert(identity, id, content, Arc::new(d.content), bytes)
                    {
                        refused.push(id);
                    }
                    continue;
                }
                let placements: Vec<(CellId, Placement, Option<Rep>)> = d
                    .instances
                    .into_iter()
                    .filter_map(|i| {
                        let child = match &i.child {
                            CellName::Name(s) => snap.cell_by_name(s),
                            CellName::Number(n) => self
                                .numbers
                                .binary_search_by_key(n, |&(num, _)| num)
                                .ok()
                                .map(|at| self.numbers[at].1),
                        }?;
                        Some((child, i.placement, i.rep))
                    })
                    .collect();
                let bytes = d.content.bytes;
                let content = edit.set_decoded(id, placements, &d.found);
                if !self
                    .cache
                    .insert(identity, id, content, Arc::new(d.content), bytes)
                {
                    refused.push(id);
                }
            }
        });
        for id in refused {
            self.mark_too_big(id);
        }
        self.fit_cache();
    }

    /// Gives the cache what the snapshot leaves of the skeleton's budget.
    pub(super) fn fit_cache(&self) {
        let used = self.snapshot().used_bytes();
        let held = self
            .decode
            .inflight
            .load(Ordering::SeqCst)
            .saturating_add(self.progress.live_bytes());
        self.cache.set_capacity(
            self.opts
                .memory_budget
                .saturating_sub(used)
                .saturating_sub(held),
        );
    }

    /// A GDSII skeleton has no cells until the spans of one scan of the record headers give
    /// them: the snapshot is replaced by one that has them (another snapshot of the same
    /// skeleton).
    fn ensure_gds_cells(&self) -> Result<(), IndexError> {
        let snap = self.snapshot();
        if snap.cell_count() > 0 {
            return Ok(());
        }
        // The spans are taken as the scan finds them, so a file with more structures than the
        // share allows stops the scan and is refused, whatever its size.
        let mut builder = SkeletonBuilder::with_budget(snap.meters_per_dbu, snap.budget)
            .on_demand_peak(snap.on_demand_peak)
            .with_identity(snap.identity);
        let mut need = 0u64;
        let mut over = false;
        let scanned = rectilis_gds::scan_structures_with(self.mapped.bytes(), |s| {
            need = need.saturating_add(cell_cost(&s.name));
            if need > snap.budget {
                over = true;
                return Err(rectilis_gds::GdsError::InvalidValue {
                    offset: s.range.start,
                    what: "more structures than the skeleton's budget allows",
                });
            }
            builder.define(&s.name, None, Some(s.range), false);
            Ok(())
        });
        if over {
            return Err(IndexError::TablesOverBudget {
                what: "skeleton cell names",
                more_than: true,
                need: snap.budget,
                limit: snap.budget,
                budget: snap.budget,
                suggested: snap.budget.saturating_mul(2),
            });
        }
        scanned?;
        self.install(builder.build());
        self.fit_cache();
        Ok(())
    }

    pub(super) fn run_prepass(
        self: &Arc<Self>,
        cancel: &CancelFlag,
        progress: &mut dyn FnMut(PrepassProgress),
    ) -> Result<(), IndexError> {
        match self.kind {
            SkeletonKind::Sequential => return Ok(()),
            SkeletonKind::Gds => self.ensure_gds_cells()?,
            SkeletonKind::Strict => {}
        }
        let pool = self.pool()?;
        let snap = self.snapshot();
        let mut total = 0u64;
        let mut todo: Vec<(u64, u64, CellId)> = Vec::new();
        for i in 0..snap.cell_count() {
            let id = CellId(i as u32);
            let Some(c) = snap.cell(id) else { continue };
            let Some(r) = c.source_range.as_ref().filter(|_| !c.ghost) else {
                continue;
            };
            total += 1;
            if !c.decoded {
                todo.push((r.end.saturating_sub(r.start), r.start, id));
            }
        }
        // Smallest first, ties by offset. The set is fixed before any decode, so it does not
        // depend on how many threads there are or which finishes first.
        todo.sort_unstable();
        let mut chosen: Vec<(CellId, u64)> = Vec::new();
        let mut sum = 0u64;
        for &(len, _, id) in &todo {
            if len > self.opts.cell_bytes || sum.saturating_add(len) > self.opts.total_bytes {
                break;
            }
            sum += len;
            chosen.push((id, len));
        }
        let mut state = PrepassProgress {
            decoded: 0,
            skipped: sat32(todo.len() - chosen.len()),
            total: sat32(total as usize),
            bytes: 0,
        };
        let mut at = 0;
        while at < chosen.len() && !cancel.is_cancelled() {
            // What a batch may take is what the cache has room for, in the decoded form: half of
            // the share at most, and no more than is left in it, so a decode that would only be
            // evicted by the next is never made. The batch is held against the cache's room while
            // it exists.
            let room = self.cache.capacity();
            let remaining = room.saturating_sub(self.cache.used_bytes());
            if remaining < MIN_BATCH_ROOM {
                break;
            }
            // An eighth of what is left is kept back for the lists a decode shrinks and the
            // snapshot an edit copies.
            let batch_cap = (room / 2).min(remaining - remaining / 8).max(1);
            let first = chosen[at]
                .1
                .saturating_mul(DECODE_BYTES_PER_SOURCE_BYTE)
                .max(MIN_DECODE_LIMIT);
            if first > batch_cap {
                // The smallest cell left would not fit (the rest are bigger): decoding it only
                // to drop it would spend the memory this is meant to keep.
                break;
            }
            let per_cell = self
                .opts
                .cell_bytes
                .saturating_mul(DECODE_BYTES_PER_SOURCE_BYTE)
                .min(batch_cap);
            let mut end = at;
            let mut limits: Vec<u64> = Vec::new();
            let mut held = 0u64;
            while end < chosen.len() && end - at < BATCH_CELLS {
                let limit = chosen[end]
                    .1
                    .saturating_mul(DECODE_BYTES_PER_SOURCE_BYTE)
                    .max(MIN_DECODE_LIMIT)
                    .min(per_cell);
                if end > at && held + limit > batch_cap {
                    break;
                }
                held += limit;
                limits.push(limit);
                end += 1;
            }
            let batch = &chosen[at..end];
            let names: Vec<(&str, Range<u64>)> = batch
                .iter()
                .map(|&(id, _)| {
                    let c = snap.cell(id);
                    (
                        c.map_or("", |c| c.name.as_str()),
                        c.and_then(|c| c.source_range.clone()).unwrap_or(0..0),
                    )
                })
                .collect();
            self.decode.inflight.store(held, Ordering::SeqCst);
            self.fit_cache();
            let results: Vec<Outcome> = pool.install(|| {
                names
                    .par_iter()
                    .zip(limits.par_iter())
                    .map_init(
                        || self.source().ok(),
                        |src, ((name, range), &limit)| match src.as_ref() {
                            Some(src) => decode_cell(src, name, range.clone(), limit, Some(cancel)),
                            None => Outcome::Dropped,
                        },
                    )
                    .collect()
            });
            self.decode.inflight.store(0, Ordering::SeqCst);
            self.fit_cache();
            let mut landed = Vec::with_capacity(results.len());
            for (&(id, len), outcome) in batch.iter().zip(results) {
                match outcome {
                    Outcome::Done(d) => {
                        state.decoded += 1;
                        state.bytes += len;
                        landed.push((id, d));
                    }
                    Outcome::Dropped | Outcome::Cancelled => state.skipped += 1,
                }
            }
            self.land(landed);
            progress(state);
            at = end;
        }
        if at < chosen.len() && !cancel.is_cancelled() {
            // The cache is full: the rest would only push out what was decoded.
            state.skipped += sat32(chosen.len() - at);
            progress(state);
        }
        Ok(())
    }
}

/// Puts `id` last in the queue of cells waiting for a decode: first in, first out, without
/// duplicates (`false` if it is there already), and at most [`MAX_PENDING`] long, the oldest
/// dropped first.
fn enqueue(q: &mut VecDeque<CellId>, id: CellId) -> bool {
    if q.contains(&id) {
        return false;
    }
    if q.len() >= MAX_PENDING {
        q.pop_front();
    }
    q.push_back(id);
    true
}

fn sat32(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

impl Skeleton {
    /// Decodes small cells in parallel, on a pool of `threads` workers of the skeleton's own (the
    /// global pool a build uses is never touched): strict OASIS by the `S_CELL_OFFSET` of each
    /// cell, GDSII by the spans of one scan of the record headers; any other OASIS returns at
    /// once. Cells are decoded smallest first, ties by offset, each only if it is at most
    /// `cell_bytes`, and decoding stops once `total_bytes` of source have been decoded. A decode
    /// records the cell's placements, its own box, its record counts and its layers, and keeps
    /// its shapes for the walks of the preview.
    ///
    /// `progress` is called after each batch, on the calling thread. A cancelled `cancel` ends
    /// the prepass with `Ok` after the batch in hand; what was decoded stays.
    pub fn prepass(
        &self,
        cancel: &CancelFlag,
        progress: &mut dyn FnMut(PrepassProgress),
    ) -> Result<(), IndexError> {
        self.inner.run_prepass(cancel, progress)
    }

    /// The largest cell, in source bytes, a query decodes on demand: `min(on_demand_bytes,
    /// on_demand_peak / DECODE_BYTES_PER_SOURCE_BYTE)`.
    pub fn effective_on_demand_bytes(&self) -> u64 {
        self.inner.effective_on_demand_bytes()
    }

    /// Whether a decode of the cell was dropped for its size (or failed): it stays an outline
    /// and is not tried again.
    pub fn too_big(&self, id: CellId) -> bool {
        self.inner.is_too_big(id)
    }

    /// How many cells wait for a decode on demand.
    pub fn pending_on_demand(&self) -> usize {
        self.inner.queue().len()
    }

    /// Waits until no cell waits for a decode on demand and none is being decoded, for at most
    /// `timeout`. `false` if it ran out.
    pub fn settle(&self, timeout: Duration) -> bool {
        let started = Instant::now();
        loop {
            let d = &self.inner.decode;
            if self.inner.queue().is_empty()
                && !d.busy.load(Ordering::SeqCst)
                && !d.kicked.load(Ordering::SeqCst)
            {
                return true;
            }
            if started.elapsed() >= timeout {
                return false;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// The most decodes on demand there have been in progress at once. Only for tests.
    #[doc(hidden)]
    pub fn decodes_in_progress_peak(&self) -> u64 {
        self.inner.decode.peak.load(Ordering::SeqCst)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_queue_is_first_in_first_out_without_duplicates_and_bounded() {
        let mut q = VecDeque::new();
        for i in [3, 1, 2, 1, 3] {
            enqueue(&mut q, CellId(i));
        }
        assert_eq!(q.iter().map(|c| c.0).collect::<Vec<_>>(), vec![3, 1, 2]);
        assert!(!enqueue(&mut q, CellId(2)));
        let mut q = VecDeque::new();
        for i in 0..(MAX_PENDING as u32 + 10) {
            assert!(enqueue(&mut q, CellId(i)));
        }
        assert_eq!(q.len(), MAX_PENDING);
        // The oldest ten went.
        assert_eq!(q.front(), Some(&CellId(10)));
        assert_eq!(q.back(), Some(&CellId(MAX_PENDING as u32 + 9)));
    }

    #[test]
    fn a_decode_is_dropped_when_it_grows_past_its_limit() {
        let case = rectilis_fixtures::cases()
            .into_iter()
            .find(|c| c.name == "boxes_layers")
            .unwrap();
        let bytes = rectilis_fixtures::library_bytes(&case.library).unwrap();
        let src = Source::open(&bytes, &rectilis_oasis::ReadOptions::default()).unwrap();
        let spans = src.gds_spans().unwrap().unwrap();
        let span = &spans[0];
        let cell = |limit: u64| decode_cell(&src, &span.name, span.range.clone(), limit, None);
        match cell(u64::MAX) {
            Outcome::Done(d) => {
                assert!(d.found.records > 0);
                assert_eq!(
                    d.content.bytes,
                    d.found.bytes
                        - d.instances.capacity() as u64 * size_of::<InstanceRaw>() as u64
                        - d.instances.iter().map(instance_heap).sum::<u64>()
                );
                // Charged as it grows, with the room its lists have reserved, so a limit under
                // the final size drops it and one well over keeps it.
                assert!(matches!(cell(d.found.bytes - 1), Outcome::Dropped));
                assert!(matches!(cell(d.found.bytes * 4), Outcome::Done(_)));
            }
            _ => panic!("the cell decodes with no limit"),
        }
        assert!(matches!(cell(1), Outcome::Dropped));
        // A cancelled flag stops it.
        let flag = CancelFlag::new();
        flag.cancel();
        let r = decode_cell(&src, &span.name, span.range.clone(), u64::MAX, Some(&flag));
        assert!(matches!(r, Outcome::Cancelled));
    }
}
