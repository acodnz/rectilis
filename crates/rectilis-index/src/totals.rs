// SPDX-License-Identifier: MIT OR Apache-2.0
//! Whole-hierarchy totals from the stored child counts, without reading an instance block.
use std::collections::{BTreeMap, HashMap};

use crate::error::IndexError;
use crate::model::{CancelFlag, CellId};
use crate::placements::placement_counts;
use crate::reader::Index;

/// Layer, datatype and whether the entry counts texts.
pub type Key = (u64, u64, bool);
/// How many of each key the hierarchy holds.
pub type Counts = BTreeMap<Key, u64>;

/// For every cell reachable from `tops`, its layer counts with each instance's cell counted once
/// per placement (repetitions included), bottom-up with saturating `u64`. Cells are visited in
/// order of `depth_below`, so a child is always done before its parent. The work is one pass over
/// the reachable cells and their distinct child edges.
pub fn expanded_totals(
    index: &Index,
    tops: &[CellId],
) -> Result<HashMap<CellId, Counts>, IndexError> {
    let mut children: HashMap<CellId, Vec<(CellId, u64)>> = HashMap::new();
    let mut stack: Vec<CellId> = tops.to_vec();
    while let Some(id) = stack.pop() {
        if children.contains_key(&id) {
            continue;
        }
        let list = index.child_counts(id)?;
        stack.extend(list.iter().map(|&(child, _)| child));
        children.insert(id, list);
    }
    let mut order: Vec<(u32, CellId)> = Vec::with_capacity(children.len());
    for &id in children.keys() {
        order.push((index.cell(id)?.depth_below, id));
    }
    order.sort_unstable();
    let mut totals: HashMap<CellId, Counts> = HashMap::with_capacity(order.len());
    for (_, id) in order {
        let mut counts = Counts::new();
        for lc in index.layer_counts(id)? {
            let e = counts
                .entry((lc.key.layer, lc.key.datatype, lc.text))
                .or_default();
            *e = e.saturating_add(lc.expanded);
        }
        for &(child, times) in &children[&id] {
            let Some(below) = totals.get(&child) else {
                // A ghost has nothing below it; anything else is out of order, which the child
                // counts' depth check at open rules out for an index that opened.
                if index.cell(child)?.ghost {
                    continue;
                }
                return Err(IndexError::Corrupt {
                    what: "child counts disagree with the cell depths",
                    offset: 0,
                });
            };
            for (&key, &n) in below {
                let e = counts.entry(key).or_default();
                *e = e.saturating_add(n.saturating_mul(times));
            }
        }
        totals.insert(id, counts);
    }
    Ok(totals)
}

/// The layer counts under `top` with every placement expanded: what
/// [`expanded_totals`]`(index, &[top])[&top]` gives, without a map per cell.
///
/// Works top-down instead: how many times each reachable cell is placed under `top`
/// ([`placement_counts`]), and then each cell's own layer counts times that. It holds one `u64`
/// per reachable cell and one [`Counts`]. Saturating `u64` throughout, so a total past `u64::MAX`
/// is `u64::MAX`, as in [`expanded_totals`]. A defined child not shallower than its parent is
/// `Corrupt` (the index refuses that at open). `cancel` is looked at once per cell; a cancelled
/// count is `Cancelled`.
pub fn top_totals_with(
    index: &Index,
    top: CellId,
    cancel: Option<&CancelFlag>,
) -> Result<Counts, IndexError> {
    let cancelled = || cancel.is_some_and(CancelFlag::is_cancelled);
    let times = placement_counts(index, top, cancel)?;
    let mut out = Counts::new();
    for (&id, &mult) in &times {
        if cancelled() {
            return Err(IndexError::Cancelled);
        }
        for lc in index.layer_counts(id)? {
            let e = out
                .entry((lc.key.layer, lc.key.datatype, lc.text))
                .or_default();
            *e = e.saturating_add(mult.saturating_mul(lc.expanded));
        }
    }
    Ok(out)
}
