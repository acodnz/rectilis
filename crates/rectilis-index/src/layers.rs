// SPDX-License-Identifier: MIT OR Apache-2.0
//! A cell's layer counts: a run of varint entries in the `LayerCounts` section, naming layers by
//! their index in the `Layers` section.
//!
//! An entry is `(layer_id << 1 | text)` as a delta from the previous entry's value (the first is
//! taken from zero), then `records`, then `expanded - records` (wrapping, so a repetition of zero
//! copies still round-trips). Entries are strictly ascending, so every delta after the first is
//! at least one.
use crate::error::IndexError;
use crate::varint::{ByteReader, put_uvarint};

/// The fewest bytes an entry takes: three varints of one byte each.
const MIN_ENTRY_LEN: usize = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// One entry of a cell's layer run: which layer, and how much of it the cell holds.
pub struct LayerEntry {
    /// Index into the `Layers` section.
    pub id: u32,
    /// The entry counts texts rather than shapes.
    pub text: bool,
    /// How many records the cell's own definition holds for it.
    pub records: u64,
    /// How many that is once every repetition is expanded.
    pub expanded: u64,
}

impl LayerEntry {
    fn value(&self) -> u64 {
        u64::from(self.id) << 1 | u64::from(self.text)
    }
}

/// Appends `entries`, which must be ascending by `(id, text)` and distinct, as one run.
pub fn put_run(out: &mut Vec<u8>, entries: &[LayerEntry]) {
    let mut prev = 0;
    for e in entries {
        debug_assert!(prev == 0 || e.value() > prev, "layer entries must ascend");
        put_uvarint(out, e.value() - prev);
        prev = e.value();
        put_uvarint(out, e.records);
        put_uvarint(out, e.expanded.wrapping_sub(e.records));
    }
}

/// Decodes the `count` entries that start at byte `first` of `section`, handing each to `f`, and
/// returns the offset just past the run. The run must lie inside the section, hold the entries it
/// claims, ascend strictly and name only layers below `layers`; anything else is `Corrupt`.
pub fn walk_run(
    section: &[u8],
    first: u64,
    count: u32,
    layers: usize,
    f: &mut dyn FnMut(LayerEntry),
) -> Result<u64, IndexError> {
    let corrupt = |what| IndexError::Corrupt {
        what,
        offset: first,
    };
    let Some(rest) = usize::try_from(first)
        .ok()
        .and_then(|first| section.get(first..))
    else {
        return Err(corrupt("cell layer counts outside their section"));
    };
    if (count as usize).saturating_mul(MIN_ENTRY_LEN) > rest.len() {
        return Err(corrupt("cell layer counts outside their section"));
    }
    let mut r = ByteReader::new(rest);
    let mut prev = 0u64;
    for n in 0..count {
        let delta = r.uvarint()?;
        if n > 0 && delta == 0 {
            return Err(corrupt("layer counts not in ascending order"));
        }
        let Some(value) = prev.checked_add(delta) else {
            return Err(corrupt("layer id out of range"));
        };
        prev = value;
        let id = value >> 1;
        if id >= layers as u64 {
            return Err(corrupt("layer id out of range"));
        }
        let records = r.uvarint()?;
        let expanded = records.wrapping_add(r.uvarint()?);
        f(LayerEntry {
            id: id as u32,
            text: value & 1 != 0,
            records,
            expanded,
        });
    }
    Ok(first + r.offset())
}
