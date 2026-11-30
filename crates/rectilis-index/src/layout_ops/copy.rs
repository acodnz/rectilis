// SPDX-License-Identifier: MIT OR Apache-2.0
//! Whole cells copied out of an index into a writer, one item at a time.
use std::collections::BTreeSet;

use super::OpError;
use super::writer::{OutputWriter, write_err};
use crate::model::{CellId, Control, PropertyRef};
use crate::query::{CellItem, LayerFilter};
use crate::reader::Index;

/// What [`copy_cells`] wrote.
#[derive(Clone, Copy, Debug, Default)]
pub struct CopyCounts {
    /// Cells written.
    pub cells: u64,
    /// Shapes written, a repetition counted once.
    pub shapes: u64,
    /// Texts written, a repetition counted once.
    pub texts: u64,
    /// Placements written, a repetition counted once.
    pub instances: u64,
}

/// Writes each cell of `start`, and every cell their instances name, unchanged except that
/// shapes and texts on layers `keep` refuses are dropped. Instances are always kept, so a cell
/// emptied of geometry stays defined. A ghost cell (referenced, never defined) is not written.
/// Cells go out in id order and each is streamed one tile or block at a time.
pub fn copy_cells(
    idx: &Index,
    w: &mut OutputWriter,
    start: impl IntoIterator<Item = CellId>,
    keep: &LayerFilter,
) -> Result<CopyCounts, OpError> {
    let allows = |key| match keep {
        LayerFilter::All => true,
        LayerFilter::Only(keys) => keys.contains(&key),
    };
    let mut pending: BTreeSet<CellId> = start.into_iter().collect();
    let mut done: BTreeSet<CellId> = BTreeSet::new();
    let mut counts = CopyCounts::default();
    while let Some(id) = pending.pop_first() {
        let info = idx.cell(id)?;
        if !done.insert(id) || info.ghost {
            continue;
        }
        let props = idx.properties(id)?;
        let of = |r: Option<PropertyRef>| r.map_or(&[][..], |r| props.element(r));
        w.begin_cell(info.name, &props.cell).map_err(write_err)?;
        let mut failure: Option<OpError> = None;
        idx.cell_content_stream(id, &mut |item| {
            let wrote = match item {
                CellItem::Shape(s) if allows(s.key) => {
                    counts.shapes += 1;
                    w.shape(s, of(s.properties))
                }
                CellItem::Text(t) if allows(t.key) => {
                    counts.texts += 1;
                    w.text(t, of(t.properties))
                }
                CellItem::Instance(i) => {
                    counts.instances += 1;
                    if let Some(child) = idx.cell_by_name(&i.child)
                        && !done.contains(&child)
                    {
                        pending.insert(child);
                    }
                    w.instance(i, of(i.properties))
                }
                _ => Ok(()),
            };
            match wrote {
                Ok(()) => Control::Continue,
                Err(e) => {
                    failure = Some(write_err(e));
                    Control::Stop
                }
            }
        })?;
        if let Some(e) = failure {
            return Err(e);
        }
        w.end_cell().map_err(write_err)?;
        counts.cells += 1;
    }
    Ok(counts)
}
