// SPDX-License-Identifier: MIT OR Apache-2.0
//! A cell's distinct children and how often each is placed: the `ChildCounts` section.
//!
//! The section starts with one varint per cell, the byte length of its run, and the runs follow
//! in cell order; the reader turns the lengths into offsets when the index is opened. An empty run
//! costs one byte. A run is a list of entries, each
//! the child's cell id as a delta from the previous entry's (the first from zero) and the child's
//! total multiplicity (the sum over the cell's instances of the child of their repetition count,
//! one for an instance without a repetition, saturating) as varints. Children ascend strictly, so
//! every delta after the first is at least one, and a multiplicity may be zero (a grid with no
//! columns). A ghost cell has an empty run. The totals let `rectilis stats` expand the hierarchy
//! without reading a single instance block.
use crate::error::IndexError;
use crate::model::CellId;
use crate::varint::{ByteReader, put_uvarint};

/// The fewest bytes an entry takes: two varints of one byte each.
const MIN_ENTRY_LEN: usize = 2;

/// Appends `entries`, ascending by child id and distinct, as one run.
pub fn put_run(out: &mut Vec<u8>, entries: &[(u32, u64)]) {
    let mut prev = 0u32;
    for (n, &(child, placements)) in entries.iter().enumerate() {
        debug_assert!(n == 0 || child > prev, "children must ascend");
        put_uvarint(out, u64::from(child - prev));
        prev = child;
        put_uvarint(out, placements);
    }
}

/// Decodes one run, handing each `(child, multiplicity)` to `f`. The run must hold whole entries,
/// ascend strictly and name only cells below `cell_count`; anything else is `Corrupt` at
/// `offset + position`.
pub fn walk_run(
    run: &[u8],
    offset: u64,
    cell_count: u32,
    f: &mut dyn FnMut(CellId, u64),
) -> Result<(), IndexError> {
    let mut r = ByteReader::new(run);
    let mut prev = 0u64;
    let mut first = true;
    while r.remaining() > 0 {
        let at = offset + r.offset();
        let corrupt = |what| IndexError::Corrupt { what, offset: at };
        if r.remaining() < MIN_ENTRY_LEN {
            return Err(corrupt("child counts end inside an entry"));
        }
        let delta = r.uvarint()?;
        if !first && delta == 0 {
            return Err(corrupt("child counts not in ascending order"));
        }
        let child = prev
            .checked_add(delta)
            .filter(|&c| c < u64::from(cell_count))
            .ok_or_else(|| corrupt("child id out of range"))?;
        prev = child;
        first = false;
        let placements = r.uvarint()?;
        f(CellId(child as u32), placements);
    }
    Ok(())
}
