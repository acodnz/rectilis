// SPDX-License-Identifier: MIT OR Apache-2.0
//! Placement search ([`PlacementSearch`]): every placement of a target cell under the top, with
//! its accumulated transform and its box in the top's coordinates. It is bounded, cancellable,
//! paged and iterative throughout, so a hierarchy as deep as the file likes never reaches the
//! native stack:
//!
//! 1. The target's ancestors under the top are found first: the cells the top reaches, by an
//!    explicit stack over the stored child counts with a bitset of `cell_count()` bits, then, in
//!    order of the stored depth below each cell, every cell with a child that is the target or
//!    an ancestor (a second bitset). Only these cells are walked later.
//! 2. The descent keeps an explicit stack. A cell entry is a cell with its accumulated transform
//!    and a place in its instance blocks: the blocks are decoded one at a time from that place
//!    ([`Index::instance_block_within`]), and each instance whose child is the target or an
//!    ancestor becomes a copies entry. A copies entry is one instance with its repetition, taken
//!    one offset at a time: the offset is worked out from the repetition when it is reached (the
//!    arithmetic of [`offsets_in`](crate::query::offsets_in), in its order), never listed ahead.
//!    An offset of the target is a result; an offset of an ancestor pushes that cell with the new
//!    transform.
//! 3. A page holds [`FindLimits::page`] results; the next page resumes from the saved stack.
//!
//! **Limits.**
//! - Every offset taken counts as an instance visited, and the descent stops after
//!   [`FindLimits::instances`] of them and says so. The limit counts copies taken, not instance
//!   records read: a cell with many records that hold neither the target nor an ancestor is read
//!   through without counting towards it (bounded by the file and cancellable, but not by the
//!   limit).
//! - What the search holds (the bitsets, the stack and the repetitions on it) is kept within
//!   [`FindLimits::memory`]. The search refuses to start when its bitsets alone pass it. A cell
//!   entry takes up to 4,096 copies entries at a time (`BATCH`) and fewer when the memory left
//!   is short, then leaves an entry to resume from (block and item) below them, so a resume
//!   decodes one block again. When not even the first copies entry fits (an explicit repetition
//!   bigger than what is left), the search is refused with a message naming the memory budget.
//! - One instance block is decoded at a time, within [`FindLimits::decode`] and never more than
//!   the file's biggest block ([`DecodeNeeds::max_block_footprint`]); a bigger block is refused
//!   before it is inflated.
//! - The stack holds, for each level of the top's depth, at most one cell entry to resume and a
//!   batch of copies entries; a child must be shallower than its parent by the stored depths, or
//!   the index is corrupt, so the levels are bounded and the descent ends.
//!
//! Transforms are composed with [`Transform::then`]; offsets are added in `i128`. A placement
//! whose offset falls outside `i64` or whose transform is not finite is counted as visited and
//! not given; a box outside `i64` is `None`. Nothing here panics on file data.
//!
//! The instances are read rather than asked for with a hierarchical query of each cell, which
//! would decode the cell's own shapes (every tile of a tiled cell) on each visit for nothing a
//! placement needs.
//!
//! [`DecodeNeeds::max_block_footprint`]: crate::DecodeNeeds::max_block_footprint
use std::collections::HashMap;

use rectilis_geom::{Point, Rect, Transform};

use crate::error::{ErrorCode, IndexError, Limit};
use crate::model::{CancelFlag, CellId, Control, Placement, Rep};
use crate::reader::Index;

/// How many times each cell is placed under `top`, repetitions counted, with `top` itself once: a
/// cell's count is the sum over the cells that place it of their count times the copies they
/// place. Only the cells `top` reaches are in the map, ghosts left out. Worked out from the
/// stored child counts, in order of `depth_below` from the deepest, so every parent is done
/// before its children; no instance block is read. Saturating `u64`. A
/// defined child not shallower than its parent is `Corrupt` (the index refuses that at open).
/// `cancel` is looked at once per cell; a cancelled count is `Cancelled`.
pub fn placement_counts(
    index: &Index,
    top: CellId,
    cancel: Option<&CancelFlag>,
) -> Result<HashMap<CellId, u64>, IndexError> {
    let cancelled = || cancel.is_some_and(CancelFlag::is_cancelled);
    let mut depth: HashMap<CellId, u32> = HashMap::new();
    let mut stack = vec![top];
    while let Some(id) = stack.pop() {
        if cancelled() {
            return Err(IndexError::Cancelled);
        }
        if depth.contains_key(&id) {
            continue;
        }
        depth.insert(id, index.cell(id)?.depth_below);
        stack.extend(index.child_counts(id)?.into_iter().map(|(child, _)| child));
    }
    let mut order: Vec<(u32, CellId)> = depth.iter().map(|(&id, &d)| (d, id)).collect();
    order.sort_unstable_by(|a, b| b.cmp(a));
    drop(depth);
    let mut times: HashMap<CellId, u64> = HashMap::with_capacity(order.len());
    times.insert(top, 1);
    for (d, id) in order {
        if cancelled() {
            return Err(IndexError::Cancelled);
        }
        let mult = times.get(&id).copied().unwrap_or(0);
        if mult == 0 {
            continue;
        }
        for (child, n) in index.child_counts(id)? {
            let info = index.cell(child)?;
            if info.ghost {
                // Nothing below a ghost, and nothing in it to list.
                continue;
            }
            if info.depth_below >= d {
                return Err(IndexError::Corrupt {
                    what: "child counts disagree with the cell depths",
                    offset: 0,
                });
            }
            let e = times.entry(child).or_default();
            *e = e.saturating_add(mult.saturating_mul(n));
        }
    }
    Ok(times)
}

/// One row of a cell list: a cell under a top, with what a list is sorted by.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CellRow {
    /// The cell.
    pub id: CellId,
    /// Its name.
    pub name: String,
    /// The area of its box in square database units; 0 for a cell with no box.
    pub area: u128,
    /// How many times it is placed under the top, repetitions counted ([`placement_counts`]).
    pub placements: u64,
    /// The shapes its own definition holds, repetitions expanded, texts not counted.
    pub shapes: u64,
}

/// What a cell list is sorted by.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CellOrder {
    /// By name.
    #[default]
    Name,
    /// By box area, the largest first.
    Area,
    /// By placements under the top, the most first.
    Placements,
    /// By own shapes, the most first.
    Shapes,
}

impl CellOrder {
    /// Every order, in the order a list offers them.
    pub const ALL: [CellOrder; 4] = [
        CellOrder::Name,
        CellOrder::Area,
        CellOrder::Placements,
        CellOrder::Shapes,
    ];

    /// The word a command line and a binding name the order by.
    pub fn word(self) -> &'static str {
        match self {
            CellOrder::Name => "name",
            CellOrder::Area => "area",
            CellOrder::Placements => "placements",
            CellOrder::Shapes => "shapes",
        }
    }

    /// The order a word names.
    pub fn of_word(word: &str) -> Option<CellOrder> {
        CellOrder::ALL.into_iter().find(|o| o.word() == word)
    }
}

/// Every cell under `top`, `top` included, one row each, sorted by `order`; ties, and the name
/// order itself, by name and then by id, so the list is the same each time.
pub fn cell_rows(
    index: &Index,
    top: CellId,
    order: CellOrder,
    cancel: Option<&CancelFlag>,
) -> Result<Vec<CellRow>, IndexError> {
    let times = placement_counts(index, top, cancel)?;
    let mut rows = Vec::with_capacity(times.len());
    for (&id, &placements) in &times {
        let cell = index.cell(id)?;
        let shapes = index
            .layer_counts(id)?
            .iter()
            .filter(|lc| !lc.text)
            .fold(0u64, |n, lc| n.saturating_add(lc.expanded));
        rows.push(CellRow {
            id,
            name: cell.name.to_owned(),
            area: cell.bbox.map_or(0, |b| b.area()),
            placements,
            shapes,
        });
    }
    sort_rows(&mut rows, order);
    Ok(rows)
}

/// Sorts `rows` by `order` as [`cell_rows`] does.
pub fn sort_rows(rows: &mut [CellRow], order: CellOrder) {
    rows.sort_by(|a, b| {
        let first = match order {
            CellOrder::Name => std::cmp::Ordering::Equal,
            CellOrder::Area => b.area.cmp(&a.area),
            CellOrder::Placements => b.placements.cmp(&a.placements),
            CellOrder::Shapes => b.shapes.cmp(&a.shapes),
        };
        first
            .then_with(|| a.name.cmp(&b.name))
            .then(a.id.0.cmp(&b.id.0))
    });
}

/// Placements on one page of a placement search, by default.
pub const PAGE_SIZE: usize = 100;

/// The instances a placement search visits before it stops, by default.
pub const INSTANCE_LIMIT: u64 = 10_000_000;

/// The most copies entries one cell entry takes before it stops and resumes later.
const BATCH: usize = 4_096;

/// Instances between looks at the cancel flag.
const CANCEL_EVERY: u64 = 4_096;

/// Why a placement search failed.
#[derive(Debug, thiserror::Error)]
pub enum FindError {
    /// The index could not be read.
    #[error("the placement search failed: {0}")]
    Index(#[from] IndexError),
    /// The search would hold, or decode, more than [`FindLimits`] allows; the message says what
    /// and by how much, and the limit says it in numbers.
    #[error("{message}")]
    OverBudget {
        /// What was over, and the option that raises it.
        message: String,
        /// `search_bytes` for what the search holds, `block_bytes` for one block it decodes.
        limit: Limit,
    },
    /// The cancel flag ended the search while it found the target's ancestors.
    #[error("the placement search was cancelled")]
    Cancelled,
}

impl FindError {
    /// The machine code of this failure.
    pub fn code(&self) -> ErrorCode {
        match self {
            FindError::Index(e) => e.code(),
            FindError::OverBudget { .. } => ErrorCode::BudgetExceeded,
            FindError::Cancelled => ErrorCode::Cancelled,
        }
    }

    /// The limit that was passed, when the failure is one, with its numbers.
    pub fn limit(&self) -> Option<Limit> {
        match self {
            FindError::Index(e) => e.limit(),
            FindError::OverBudget { limit, .. } => Some(*limit),
            FindError::Cancelled => None,
        }
    }
}

/// One placement found: the transform from the target's coordinates to the top's, and the
/// target's box there (`None` when the target has no box or the box falls outside `i64`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placed {
    /// From the target's coordinates to the top cell's.
    pub transform: Transform,
    /// The target's box there, where it has one that fits.
    pub bbox: Option<Rect>,
}

/// The bounds of a placement search.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FindLimits {
    /// Results on one page.
    pub page: usize,
    /// Instances visited before the search stops.
    pub instances: u64,
    /// Bytes the search may hold: its bitsets, its stack and the repetitions on it.
    pub memory: u64,
    /// Bytes one instance block may take to decode; the file's biggest block is used when that
    /// is less (`u64::MAX`: the file's biggest block).
    pub decode: u64,
}

impl FindLimits {
    /// The default page and instance limits ([`PAGE_SIZE`], [`INSTANCE_LIMIT`]), holding at most
    /// `memory` bytes.
    pub fn new(memory: u64) -> FindLimits {
        FindLimits {
            page: PAGE_SIZE,
            instances: INSTANCE_LIMIT,
            memory,
            decode: u64::MAX,
        }
    }

    /// What one block may take to decode in `index`: [`decode`](Self::decode), and never more
    /// than the index's biggest block.
    pub fn decode_in(&self, index: &Index) -> u64 {
        self.decode.min(index.decode_needs().max_block_footprint)
    }
}

/// How a page ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FindEnd {
    /// The page is full and there may be more: ask for the next one.
    Page,
    /// Every placement has been found.
    Done,
    /// The search visited its limit of instances and stopped.
    InstanceLimit,
    /// The cancel flag ended the page; the search is to be dropped.
    Cancelled,
}

/// One page of placements.
#[derive(Clone, Debug, PartialEq)]
pub struct FindPage {
    /// The placements this page found.
    pub found: Vec<Placed>,
    /// Why the page stopped.
    pub end: FindEnd,
}

/// A set of `cell_count()` bits.
struct Bits(Vec<u64>);

impl Bits {
    fn new(n: u32) -> Bits {
        Bits(vec![0; (n as usize).div_ceil(64)])
    }

    fn bytes(n: u32) -> u64 {
        u64::from(n).div_ceil(64) * 8
    }

    fn get(&self, c: CellId) -> bool {
        let i = c.0 as usize;
        self.0.get(i / 64).is_some_and(|w| (w >> (i % 64)) & 1 == 1)
    }

    /// Sets the bit; whether it was clear (false too for a bit past the end).
    fn set(&mut self, c: CellId) -> bool {
        let i = c.0 as usize;
        match self.0.get_mut(i / 64) {
            Some(w) => {
                let was = (*w >> (i % 64)) & 1 == 1;
                *w |= 1 << (i % 64);
                !was
            }
            None => false,
        }
    }

    fn clear(&mut self, c: CellId) {
        if let Some(w) = self.0.get_mut(c.0 as usize / 64) {
            *w &= !(1u64 << (c.0 % 64));
        }
    }

    /// The cells whose bit is set, in order.
    fn ones(&self) -> impl Iterator<Item = CellId> + '_ {
        self.0.iter().enumerate().flat_map(|(w, &word)| {
            let mut left = word;
            std::iter::from_fn(move || {
                if left == 0 {
                    return None;
                }
                let b = left.trailing_zeros();
                left &= left - 1;
                Some(CellId(w as u32 * 64 + b))
            })
        })
    }
}

enum Frame {
    /// The instances of `cell`, placed by `transform`, from item `item` of block `block` on.
    Cell {
        cell: CellId,
        depth: u32,
        transform: Transform,
        block: u32,
        item: u32,
    },
    /// The copies of one instance of a cell of depth `depth` placed by `parent`, from offset
    /// `next` on.
    Copies {
        child: CellId,
        depth: u32,
        parent: Transform,
        placement: Placement,
        rep: Option<Rep>,
        next: u64,
    },
}

impl Frame {
    fn bytes(&self) -> u64 {
        let rep = match self {
            Frame::Copies {
                rep: Some(Rep::Explicit(v)),
                ..
            } => (v.capacity() * size_of::<Point>()) as u64,
            _ => 0,
        };
        size_of::<Frame>() as u64 + rep
    }
}

/// The offset of copy `k` of a repetition, in the order `offsets_in` gives them without a region:
/// a grid by column, then by row within it. `None` past the last copy; `Some(None)` for a copy
/// whose offset is outside `i64`.
fn nth_offset(rep: Option<&Rep>, k: u64) -> Option<Option<Point>> {
    match rep {
        None => (k == 0).then_some(Some(Point::new(0, 0))),
        Some(Rep::Explicit(v)) => usize::try_from(k)
            .ok()
            .and_then(|k| v.get(k))
            .map(|p| Some(*p)),
        Some(Rep::Grid {
            cols,
            rows,
            col_step,
            row_step,
        }) => {
            if *rows == 0 || k / rows >= *cols {
                return None;
            }
            let (i, j) = (i128::from(k / rows), i128::from(k % rows));
            let x = i * i128::from(col_step.x) + j * i128::from(row_step.x);
            let y = i * i128::from(col_step.y) + j * i128::from(row_step.y);
            Some(match (i64::try_from(x), i64::try_from(y)) {
                (Ok(x), Ok(y)) => Some(Point::new(x, y)),
                _ => None,
            })
        }
    }
}

fn finite(t: &Transform) -> bool {
    t.dx.is_finite()
        && t.dy.is_finite()
        && t.magnification.is_finite()
        && t.rotation_deg.is_finite()
}

fn too_big(what: &str, need: u64, limits: &FindLimits) -> FindError {
    FindError::OverBudget {
        message: format!(
            "the placement search needs more than {need} bytes for {what}, over the {} bytes the \
             memory budget allows it; raise the memory budget",
            limits.memory
        ),
        limit: search_limit(need, limits.memory),
    }
}

/// What the search holds, over `memory`: `need` is a floor, since the search stopped there.
fn search_limit(need: u64, memory: u64) -> Limit {
    Limit {
        need: Some(need),
        need_at_least: true,
        ..Limit::of("search_bytes", memory)
    }
}

/// A placement search under way: the target's ancestors and the saved stack. See the module
/// notes.
pub struct PlacementSearch {
    top: CellId,
    target: CellId,
    target_bbox: Option<Rect>,
    limits: FindLimits,
    /// The target's ancestors under the top (the target is not among them).
    ancestors: Bits,
    ancestor_bytes: u64,
    stack: Vec<Frame>,
    stack_bytes: u64,
    /// The top itself is the target, and has not been given yet.
    top_pending: bool,
    instances: u64,
    found: u64,
    outside: u64,
    finished: bool,
    /// What one block may take to decode.
    decode: u64,
    blocks_read: u64,
}

impl PlacementSearch {
    /// Starts a search for the placements of `target` under `top` and finds the target's
    /// ancestors (step 1 of the module notes). `Err` with a message for a cell that is not
    /// there, a search that would hold more than `limits.memory`, a corrupt index or a cancel.
    pub fn new(
        index: &Index,
        top: CellId,
        target: CellId,
        limits: FindLimits,
        cancel: &CancelFlag,
    ) -> Result<PlacementSearch, FindError> {
        let n = index.cell_count();
        let top_info = index.cell(top)?;
        let target_info = index.cell(target)?;
        let (top_depth, target_depth) = (top_info.depth_below, target_info.depth_below);
        let target_bbox = target_info.bbox;
        let bits = Bits::bytes(n);
        if 2 * bits > limits.memory {
            return Err(too_big("its bitsets of the cells", 2 * bits, &limits));
        }
        // The cells the top reaches; each is pushed once.
        let mut reached = Bits::new(n);
        reached.set(top);
        let mut stack = vec![top];
        let mut walked = 0u64;
        while let Some(c) = stack.pop() {
            walked += 1;
            if walked.is_multiple_of(1_024) && cancel.is_cancelled() {
                return Err(FindError::Cancelled);
            }
            for (child, _) in index.child_counts(c)? {
                if reached.set(child) {
                    stack.push(child);
                }
            }
            let held = 2 * bits + (stack.capacity() * size_of::<CellId>()) as u64;
            if held > limits.memory {
                return Err(too_big("the cells under the top", held, &limits));
            }
        }
        drop(stack);
        let mut ancestors = Bits::new(n);
        let under = target == top || reached.get(target);
        if under && target != top {
            // The cells deeper than the target, shallowest first: a cell is an ancestor when a
            // child of it is the target or an ancestor, and its children come before it.
            let mut order: Vec<(u32, u32)> = Vec::new();
            for id in reached.ones() {
                let info = index.cell(id)?;
                if info.depth_below > target_depth && !info.ghost {
                    order.push((info.depth_below, id.0));
                    let held = 2 * bits + (order.capacity() * size_of::<(u32, u32)>()) as u64;
                    if held > limits.memory {
                        return Err(too_big("the cells under the top", held, &limits));
                    }
                }
            }
            order.sort_unstable();
            for (k, &(_, id)) in order.iter().enumerate() {
                if (k as u64).is_multiple_of(1_024) && cancel.is_cancelled() {
                    return Err(FindError::Cancelled);
                }
                let id = CellId(id);
                let up = index
                    .child_counts(id)?
                    .iter()
                    .any(|&(c, _)| c == target || ancestors.get(c));
                if up {
                    ancestors.set(id);
                }
            }
        }
        drop(reached);
        let mut search = PlacementSearch {
            top,
            target,
            target_bbox,
            limits,
            ancestors,
            ancestor_bytes: bits,
            stack: Vec::new(),
            stack_bytes: 0,
            top_pending: target == top,
            instances: 0,
            found: 0,
            outside: 0,
            finished: false,
            decode: limits.decode_in(index),
            blocks_read: 0,
        };
        if under && target != top {
            search.push(Frame::Cell {
                cell: top,
                depth: top_depth,
                transform: Transform::IDENTITY,
                block: 0,
                item: 0,
            });
        }
        Ok(search)
    }

    /// The search with every cell `hidden` leaves out not walked into: no placement inside one,
    /// nor of one, is found, and a placement found is boxed by what is left of the cell it places.
    pub fn leaving_out(mut self, hidden: &crate::query::HiddenCells) -> PlacementSearch {
        if hidden.leaves_out(self.target) {
            while self.pop().is_some() {}
            self.top_pending = false;
        }
        if let Some(b) = hidden.changed_bbox(self.target) {
            self.target_bbox = b;
        }
        let out: Vec<CellId> = self
            .ancestors
            .ones()
            .filter(|&c| hidden.leaves_out(c))
            .collect();
        for c in out {
            self.ancestors.clear(c);
        }
        self
    }

    /// The cell the search starts from.
    pub fn top(&self) -> CellId {
        self.top
    }

    /// The cell it looks for.
    pub fn target(&self) -> CellId {
        self.target
    }

    /// What the search is held to.
    pub fn limits(&self) -> FindLimits {
        self.limits
    }

    /// Instances visited so far.
    pub fn instances(&self) -> u64 {
        self.instances
    }

    /// Placements found so far.
    pub fn found(&self) -> u64 {
        self.found
    }

    /// Placements whose offset or transform fell outside what can be worked with: counted as
    /// visited, not given.
    pub fn outside(&self) -> u64 {
        self.outside
    }

    /// What the search holds now: the ancestor bitset and the stack.
    pub fn bytes(&self) -> u64 {
        self.ancestor_bytes + self.stack_bytes
    }

    /// Whether the search has nothing more to give: every placement found, or the limit reached.
    pub fn is_finished(&self) -> bool {
        self.finished
    }

    fn push(&mut self, f: Frame) {
        self.stack_bytes += f.bytes();
        self.stack.push(f);
    }

    fn pop(&mut self) -> Option<Frame> {
        let f = self.stack.pop()?;
        self.stack_bytes = self.stack_bytes.saturating_sub(f.bytes());
        Some(f)
    }

    /// The next page: until it holds `limits.page` results, the search is done, the limit of
    /// instances is reached or `cancel` is set (a cancelled search is to be dropped).
    pub fn next_page(&mut self, index: &Index, cancel: &CancelFlag) -> Result<FindPage, FindError> {
        let mut found = Vec::new();
        let page = self.limits.page.max(1);
        if self.finished {
            return Ok(FindPage {
                found,
                end: FindEnd::Done,
            });
        }
        if std::mem::take(&mut self.top_pending) {
            self.found += 1;
            found.push(Placed {
                transform: Transform::IDENTITY,
                bbox: self.target_bbox,
            });
        }
        let end = loop {
            if cancel.is_cancelled() {
                break FindEnd::Cancelled;
            }
            if found.len() >= page && !self.stack.is_empty() {
                break FindEnd::Page;
            }
            let Some(frame) = self.pop() else {
                self.finished = true;
                break FindEnd::Done;
            };
            match frame {
                Frame::Cell {
                    cell,
                    depth,
                    transform,
                    block,
                    item,
                } => {
                    if !self.scan(index, cell, depth, transform, (block, item), cancel)? {
                        break FindEnd::Cancelled;
                    }
                }
                Frame::Copies {
                    child,
                    depth,
                    parent,
                    placement,
                    rep,
                    next,
                } => {
                    let Some(offset) = nth_offset(rep.as_ref(), next) else {
                        continue;
                    };
                    if self.instances >= self.limits.instances {
                        self.finished = true;
                        break FindEnd::InstanceLimit;
                    }
                    self.instances += 1;
                    if nth_offset(rep.as_ref(), next + 1).is_some() {
                        self.push(Frame::Copies {
                            child,
                            depth,
                            parent,
                            placement,
                            rep,
                            next: next + 1,
                        });
                    }
                    let t = offset
                        .map(|o| placement.transform(o).then(&parent))
                        .filter(finite);
                    let Some(t) = t else {
                        self.outside += 1;
                        continue;
                    };
                    if child == self.target {
                        self.found += 1;
                        found.push(Placed {
                            transform: t,
                            bbox: self.target_bbox.and_then(|b| t.apply_rect(&b)),
                        });
                        continue;
                    }
                    let info = index.cell(child)?;
                    if info.depth_below >= depth {
                        return Err(FindError::Index(IndexError::Corrupt {
                            what: "child counts disagree with the cell depths",
                            offset: 0,
                        }));
                    }
                    self.push(Frame::Cell {
                        cell: child,
                        depth: info.depth_below,
                        transform: t,
                        block: 0,
                        item: 0,
                    });
                }
            }
        };
        Ok(FindPage { found, end })
    }

    /// Decodes the instance blocks of `cell` from `from` (block, item) and pushes up to [`BATCH`]
    /// copies entries (fewer when the memory left is short), with the cell entry to resume from
    /// below them when it stopped early. Refused when not even the first copies entry fits, or a
    /// block is bigger than the search may decode. `false` when cancelled.
    fn scan(
        &mut self,
        index: &Index,
        cell: CellId,
        depth: u32,
        transform: Transform,
        from: (u32, u32),
        cancel: &CancelFlag,
    ) -> Result<bool, FindError> {
        let (target, ancestors) = (self.target, &self.ancestors);
        let room = self
            .limits
            .memory
            .saturating_sub(self.ancestor_bytes + self.stack_bytes);
        let blocks = index.instance_block_count(cell)?;
        let mut batch: Vec<Frame> = Vec::new();
        let mut batch_bytes = 0u64;
        let mut resume: Option<(u32, u32)> = None;
        let mut cancelled = false;
        let mut too_big: Option<(usize, u64)> = None;
        let mut streamed = 0u64;
        for k in from.0..blocks {
            let first = if k == from.0 { from.1 } else { 0 };
            let mut i = 0u32;
            self.blocks_read += 1;
            let decoded = index.instance_block_within(cell, k, self.decode, &mut |inst| {
                let at = i;
                i += 1;
                if at < first {
                    return Control::Continue;
                }
                streamed += 1;
                if streamed.is_multiple_of(CANCEL_EVERY) && cancel.is_cancelled() {
                    cancelled = true;
                    return Control::Stop;
                }
                if inst.child != target && !ancestors.get(inst.child) {
                    return Control::Continue;
                }
                let f = Frame::Copies {
                    child: inst.child,
                    depth,
                    parent: transform,
                    placement: inst.placement,
                    rep: inst.rep,
                    next: 0,
                };
                let bytes = f.bytes();
                if batch_bytes + bytes > room {
                    if batch.is_empty() {
                        let offsets = match &f {
                            Frame::Copies {
                                rep: Some(Rep::Explicit(v)),
                                ..
                            } => v.len(),
                            _ => 0,
                        };
                        too_big = Some((offsets, bytes));
                    } else {
                        resume = Some((k, at));
                    }
                    return Control::Stop;
                }
                batch_bytes += bytes;
                batch.push(f);
                if batch.len() >= BATCH {
                    resume = Some((k, at + 1));
                    return Control::Stop;
                }
                Control::Continue
            });
            decoded.map_err(|e| self.block_error(e))?;
            if let Some((offsets, bytes)) = too_big {
                let what = if offsets > 0 {
                    format!("an explicit repetition of {offsets} offsets")
                } else {
                    "one more placement on its stack".to_string()
                };
                let memory = self.limits.memory;
                return Err(FindError::OverBudget {
                    message: format!(
                        "the placement search cannot hold {what}: it needs {bytes} bytes, over \
                         the {room} left of the {memory} bytes the memory budget allows \
                         the search; raise the memory budget"
                    ),
                    limit: search_limit((memory - room).saturating_add(bytes), memory),
                });
            }
            if cancelled || resume.is_some() {
                break;
            }
        }
        if cancelled {
            // A cancelled search is dropped; the entry is put back as it was all the same.
            self.push(Frame::Cell {
                cell,
                depth,
                transform,
                block: from.0,
                item: from.1,
            });
            return Ok(false);
        }
        if let Some((block, item)) = resume {
            self.push(Frame::Cell {
                cell,
                depth,
                transform,
                block,
                item,
            });
        }
        for f in batch.into_iter().rev() {
            self.push(f);
        }
        Ok(true)
    }

    /// A block the search could not decode, in terms of the memory budget when it was too big.
    fn block_error(&self, e: IndexError) -> FindError {
        match e {
            IndexError::BudgetExceeded { what } => FindError::OverBudget {
                message: format!(
                    "the placement search cannot decode an instance block of this file within \
                     the {} bytes the memory budget allows it ({what}); raise the memory budget",
                    self.decode
                ),
                limit: Limit::of("block_bytes", self.decode),
            },
            e => FindError::Index(e),
        }
    }

    /// Instance blocks decoded so far (a resumed block counts again).
    pub fn blocks_read(&self) -> u64 {
        self.blocks_read
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::query::offsets_in;

    /// The offsets worked out one at a time are those `offsets_in` lists, in its order.
    #[test]
    fn nth_offset_follows_offsets_in() {
        let base = Rect {
            min: Point::new(0, 0),
            max: Point::new(1, 1),
        };
        let reps = [
            None,
            Some(Rep::Grid {
                cols: 4,
                rows: 3,
                col_step: Point::new(10, 1),
                row_step: Point::new(-2, 7),
            }),
            Some(Rep::Grid {
                cols: 5,
                rows: 1,
                col_step: Point::new(3, 0),
                row_step: Point::new(0, 0),
            }),
            Some(Rep::Explicit(vec![Point::new(5, 5), Point::new(-1, 2)])),
            Some(Rep::Grid {
                cols: 0,
                rows: 3,
                col_step: Point::new(1, 0),
                row_step: Point::new(0, 1),
            }),
        ];
        for rep in &reps {
            let want: Vec<Point> = offsets_in(&base, rep.as_ref(), None).collect();
            let got: Vec<Point> = (0..)
                .map_while(|k| nth_offset(rep.as_ref(), k))
                .map(|p| p.unwrap())
                .collect();
            assert_eq!(got, want, "{rep:?}");
        }
        // An offset outside i64 is reported, not wrapped.
        let far = Rep::Grid {
            cols: 3,
            rows: 1,
            col_step: Point::new(i64::MAX, 0),
            row_step: Point::new(0, 0),
        };
        assert_eq!(
            nth_offset(Some(&far), 1),
            Some(Some(Point::new(i64::MAX, 0)))
        );
        assert_eq!(nth_offset(Some(&far), 2), Some(None));
        assert_eq!(nth_offset(Some(&far), 3), None);
    }
}
