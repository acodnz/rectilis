// SPDX-License-Identifier: MIT OR Apache-2.0
//! A packed R-tree over `i64` boxes, built bottom-up from Hilbert-sorted items.
use std::ops::Range;

use rectilis_geom::{Point, Rect};
use zerocopy::little_endian::{I64, U32, U64};
use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout};

use crate::error::IndexError;
use crate::format::NodeSummaryRecord;
use crate::model::Control;

/// How many children a node holds.
pub const FANOUT: usize = 16;
/// Set in `Node::count` on a leaf.
pub const LEAF: u32 = 0x8000_0000;

/// One node. A leaf's `first..first + count` indexes the items; an inner node's indexes the
/// nodes. Bit 31 of `count` marks a leaf.
#[derive(FromBytes, IntoBytes, Immutable, KnownLayout, Clone, Copy, Debug)]
#[repr(C)]
pub struct Node {
    /// The node's box, lower x.
    pub min_x: I64,
    /// The node's box, lower y.
    pub min_y: I64,
    /// The node's box, upper x.
    pub max_x: I64,
    /// The node's box, upper y.
    pub max_y: I64,
    /// The first child, which is an item for a leaf and a node otherwise.
    pub first: U32,
    /// How many children follow it, with [`LEAF`] set on a leaf.
    pub count: U32,
}

const _: () = assert!(std::mem::size_of::<Node>() == 40);

impl Node {
    /// Whether this is a leaf, and for a leaf its item count.
    pub fn is_leaf(&self) -> bool {
        self.count.get() & LEAF != 0
    }

    /// The node's box.
    pub fn rect(&self) -> Rect {
        self.bounds()
    }

    fn new(r: &Rect, first: u32, count: u32) -> Node {
        Node {
            min_x: I64::new(r.min.x),
            min_y: I64::new(r.min.y),
            max_x: I64::new(r.max.x),
            max_y: I64::new(r.max.y),
            first: U32::new(first),
            count: U32::new(count),
        }
    }

    fn bounds(&self) -> Rect {
        Rect {
            min: Point::new(self.min_x.get(), self.min_y.get()),
            max: Point::new(self.max_x.get(), self.max_y.get()),
        }
    }
}

const HILBERT_ORDER: u32 = 16;

/// The Hilbert curve index of cell `(x, y)` on a `2^16` square.
fn hilbert_index(mut x: u32, mut y: u32) -> u32 {
    let n = 1u32 << HILBERT_ORDER;
    let mut d = 0u32;
    let mut s = n / 2;
    while s > 0 {
        let rx = u32::from(x & s != 0);
        let ry = u32::from(y & s != 0);
        d = d.wrapping_add(s.wrapping_mul(s).wrapping_mul((3 * rx) ^ ry));
        if ry == 0 {
            if rx == 1 {
                x = n - 1 - x;
                y = n - 1 - y;
            }
            std::mem::swap(&mut x, &mut y);
        }
        s /= 2;
    }
    d
}

fn centre(r: &Rect) -> (i128, i128) {
    (
        (i128::from(r.min.x) + i128::from(r.max.x)).div_euclid(2),
        (i128::from(r.min.y) + i128::from(r.max.y)).div_euclid(2),
    )
}

/// Sorts items in place by the Hilbert index (order 16) of each box centre within the bounds of
/// all centres. Ties keep the order of the item ids, so the result is deterministic.
pub fn hilbert_sort(items: &mut [(Rect, u32)]) {
    if items.len() < 2 {
        return;
    }
    let (mut lo, mut hi) = ((i128::MAX, i128::MAX), (i128::MIN, i128::MIN));
    for (r, _) in items.iter() {
        let c = centre(r);
        lo = (lo.0.min(c.0), lo.1.min(c.1));
        hi = (hi.0.max(c.0), hi.1.max(c.1));
    }
    let span = (hi.0 - lo.0).max(hi.1 - lo.1).max(1) as u128;
    let top = (1u128 << HILBERT_ORDER) - 1;
    let cell = |v: i128, min: i128| ((v - min) as u128 * top / span) as u32;
    items.sort_by_cached_key(|(r, id)| {
        let c = centre(r);
        (hilbert_index(cell(c.0, lo.0), cell(c.1, lo.1)), *id)
    });
}

/// Builds the tree over `items`, already in the order the caller wants (see `hilbert_sort`).
/// `leaf_sizes` partitions `items` in order: one leaf per entry, each size `1..=0x7FFF_FFFF`
/// (bit 31 of a node's count is the leaf flag) and the sum equal to `items.len()`; anything else
/// panics in debug builds and gives an empty `Vec` in release. Leaves come first (leaf `k` is
/// node `k`), then `FANOUT` consecutive nodes per parent level by level, the root last.
pub fn build(items: &[(Rect, u32)], leaf_sizes: &[u32]) -> Vec<Node> {
    let total: u64 = leaf_sizes.iter().map(|&s| u64::from(s)).sum();
    let valid = total == items.len() as u64
        && items.len() <= u32::MAX as usize
        && leaf_sizes.iter().all(|&s| s >= 1 && s & LEAF == 0);
    debug_assert!(valid, "leaf sizes must partition the items");
    if !valid || items.is_empty() {
        return Vec::new();
    }
    let mut nodes: Vec<Node> = Vec::with_capacity(leaf_sizes.len() + leaf_sizes.len() / FANOUT + 1);
    let mut first = 0usize;
    for &size in leaf_sizes {
        let group = &items[first..first + size as usize];
        let bounds = union_all(group.iter().map(|(r, _)| *r));
        nodes.push(Node::new(&bounds, first as u32, size | LEAF));
        first += size as usize;
    }
    let mut level = 0..nodes.len();
    while level.len() > 1 {
        let next_start = nodes.len();
        let mut at = level.start;
        while at < level.end {
            let end = (at + FANOUT).min(level.end);
            let bounds = union_all(nodes[at..end].iter().map(Node::bounds));
            nodes.push(Node::new(&bounds, at as u32, (end - at) as u32));
            at = end;
        }
        level = next_start..nodes.len();
    }
    nodes
}

fn union_all(mut it: impl Iterator<Item = Rect>) -> Rect {
    let first = it.next().expect("a group is never empty");
    it.fold(first, |a, r| a.union(&r))
}

/// Visits, in index order, every leaf whose box meets `region`, with the range of items it
/// holds. A node's children must have indices strictly below its own, a node may be reached only
/// once and a leaf's range must lie inside `item_count`; anything else is `Corrupt`, which keeps
/// the walk to at most `nodes.len()` steps. Returns `Stop` if `visit` did.
pub fn search(
    nodes: &[Node],
    item_count: u32,
    region: &Rect,
    visit: &mut dyn FnMut(u32, Range<u32>) -> Control,
) -> Result<Control, IndexError> {
    let corrupt = |what: &'static str, at: usize| IndexError::Corrupt {
        what,
        offset: (at * std::mem::size_of::<Node>()) as u64,
    };
    if nodes.is_empty() {
        return Ok(Control::Continue);
    }
    let mut seen = vec![0u64; nodes.len().div_ceil(64)];
    let mut stack = vec![nodes.len() - 1];
    while let Some(at) = stack.pop() {
        let bit = 1u64 << (at % 64);
        if seen[at / 64] & bit != 0 {
            return Err(corrupt("R-tree node reached twice", at));
        }
        seen[at / 64] |= bit;
        let node = &nodes[at];
        let (first, count) = (node.first.get(), node.count.get());
        if count & LEAF != 0 {
            let count = count & !LEAF;
            if u64::from(first) + u64::from(count) > u64::from(item_count) {
                return Err(corrupt("R-tree leaf range past the item count", at));
            }
            if node.bounds().intersects(region)
                && visit(at as u32, first..first + count) == Control::Stop
            {
                return Ok(Control::Stop);
            }
        } else {
            let end = u64::from(first) + u64::from(count);
            if count as usize > FANOUT || end > at as u64 {
                return Err(corrupt("R-tree child index not below its parent", at));
            }
            if node.bounds().intersects(region) {
                stack.extend((first as usize..end as usize).rev());
            }
        }
    }
    Ok(Control::Continue)
}

/// Whether `nodes[at]` has children below it (it is an inner node reaching only lower indices),
/// as `search` requires.
fn child_range(nodes: &[Node], at: usize) -> Option<std::ops::Range<usize>> {
    let node = nodes.get(at)?;
    let (first, count) = (node.first.get(), node.count.get());
    let end = u64::from(first) + u64::from(count);
    (count & LEAF == 0 && count as usize <= FANOUT && end <= at as u64)
        .then_some(first as usize..end as usize)
}

/// A node's summary from its children's: the saturating sums. `leaves` are the summaries of the
/// leaf nodes in order (leaf `k` is node `k`); a leaf without one counts for nothing. Nodes are
/// summed in index order, which is bottom-up since children have lower indices than parents; one
/// that does not follow that is given an empty summary.
pub fn sum_up(nodes: &[Node], leaves: &[NodeSummaryRecord]) -> Vec<NodeSummaryRecord> {
    let mut out: Vec<NodeSummaryRecord> = Vec::with_capacity(nodes.len());
    let mut leaf = 0usize;
    for (at, node) in nodes.iter().enumerate() {
        let rec = if node.is_leaf() {
            let r = leaves.get(leaf).copied();
            leaf += 1;
            r
        } else {
            child_range(nodes, at).map(|kids| {
                let (mut placements, mut area) = (0u64, 0u64);
                for k in &out[kids] {
                    placements = placements.saturating_add(k.placements.get());
                    area = area.saturating_add(k.area.get());
                }
                NodeSummaryRecord {
                    placements: U64::new(placements),
                    area: U64::new(area),
                }
            })
        };
        out.push(rec.unwrap_or(NodeSummaryRecord {
            placements: U64::new(0),
            area: U64::new(0),
        }));
    }
    out
}

/// Every node's box from the leaves' boxes, as [`sum_up`] sums their summaries: `leaves` are the
/// boxes of the leaf nodes in order, `None` for a leaf that holds nothing, and an inner node's box
/// is the union of its children's (`None` when none of them has one). An inner node whose
/// children are out of place is `Corrupt`, as [`search`] and [`walk`] find it: a node given no box
/// is passed over, so a box left out for it would hide what is below it.
pub fn rects_up(nodes: &[Node], leaves: &[Option<Rect>]) -> Result<Vec<Option<Rect>>, IndexError> {
    let mut out: Vec<Option<Rect>> = Vec::with_capacity(nodes.len());
    let mut leaf = 0usize;
    for (at, node) in nodes.iter().enumerate() {
        let r = if node.is_leaf() {
            let r = leaves.get(leaf).copied().flatten();
            leaf += 1;
            r
        } else {
            let kids = child_range(nodes, at).ok_or(IndexError::Corrupt {
                what: "R-tree child index not below its parent",
                offset: (at * std::mem::size_of::<Node>()) as u64,
            })?;
            out[kids]
                .iter()
                .flatten()
                .copied()
                .reduce(|a, b| a.union(&b))
        };
        out.push(r);
    }
    Ok(out)
}

/// Checks that every inner node's summary is the saturating sum of its children's; returns the
/// index of the first that is not (or whose children are out of place, or whose summaries are
/// missing).
pub fn first_inconsistent_summary(nodes: &[Node], sums: &[NodeSummaryRecord]) -> Option<usize> {
    for (at, node) in nodes.iter().enumerate() {
        if node.is_leaf() {
            continue;
        }
        let kids = child_range(nodes, at).and_then(|kids| sums.get(kids));
        let (Some(kids), Some(s)) = (kids, sums.get(at)) else {
            return Some(at);
        };
        let (mut placements, mut area) = (0u64, 0u64);
        for k in kids {
            placements = placements.saturating_add(k.placements.get());
            area = area.saturating_add(k.area.get());
        }
        if s.placements.get() != placements || s.area.get() != area {
            return Some(at);
        }
    }
    None
}

/// What `walk`'s callback decides about a node.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Neither descend into the node nor do anything more with it: it was handled, or lies
    /// outside what is wanted. A leaf is always `Skip`ped by the walk itself; its callback reads
    /// the items.
    Skip,
    /// Walk the node's children (an inner node), in index order.
    Descend,
    /// End the walk.
    Stop,
}

/// Walks the tree from the root, depth first with children in index order, asking `step` about
/// each node reached before anything below it. The structural rules are those of [`search`]
/// (children below their parent, a node reached once, a leaf's range inside `item_count`), so the
/// walk takes at most `nodes.len()` steps. Returns `Stop` if `step` did.
pub fn walk<E: From<IndexError>>(
    nodes: &[Node],
    item_count: u32,
    step: &mut dyn FnMut(u32, &Node) -> Result<Step, E>,
) -> Result<Control, E> {
    let corrupt = |what: &'static str, at: usize| {
        E::from(IndexError::Corrupt {
            what,
            offset: (at * std::mem::size_of::<Node>()) as u64,
        })
    };
    if nodes.is_empty() {
        return Ok(Control::Continue);
    }
    let mut seen = vec![0u64; nodes.len().div_ceil(64)];
    let mut stack = vec![nodes.len() - 1];
    while let Some(at) = stack.pop() {
        let bit = 1u64 << (at % 64);
        if seen[at / 64] & bit != 0 {
            return Err(corrupt("R-tree node reached twice", at));
        }
        seen[at / 64] |= bit;
        let node = &nodes[at];
        let (first, count) = (node.first.get(), node.count.get());
        let leaf = count & LEAF != 0;
        if leaf {
            let count = count & !LEAF;
            if u64::from(first) + u64::from(count) > u64::from(item_count) {
                return Err(corrupt("R-tree leaf range past the item count", at));
            }
        } else {
            let end = u64::from(first) + u64::from(count);
            if count as usize > FANOUT || end > at as u64 {
                return Err(corrupt("R-tree child index not below its parent", at));
            }
        }
        match step(at as u32, node)? {
            Step::Stop => return Ok(Control::Stop),
            Step::Descend if !leaf => {
                let end = u64::from(first) + u64::from(count);
                stack.extend((first as usize..end as usize).rev());
            }
            Step::Descend | Step::Skip => {}
        }
    }
    Ok(Control::Continue)
}
