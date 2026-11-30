// SPDX-License-Identifier: MIT OR Apache-2.0
//! A fingerprint per cell: one number standing for the whole of what that cell holds, its
//! children folded in, so two files can be told where they agree without their geometry being
//! compared shape by shape.
//!
//! The guarantee runs one way only, and everything built on it depends on which way.
//!
//! * Equal fingerprints mean the same content, down to the bottom of the hierarchy.
//! * Different fingerprints mean only "not shown to be the same". The same geometry written as a
//!   repetition in one file and as separate copies in the other fingerprints differently, as does
//!   a placement at 0 degrees against one at 360. Those are false negatives, and a caller that
//!   uses the number to skip work simply does not skip: it does the comparison it would have done
//!   anyway. A false positive would be unsound, which is why the fingerprint is taken over every
//!   field rather than over anything's `Debug` text, and why it is 128 bits wide.
//!
//! What is deliberately not content: the order shapes are stored in, which is a property of the
//! file and the index rather than of the layout, and a cell's name, so that two files can be lined
//! up by name and then compared by fingerprint.
use std::collections::HashMap;

use xxhash_rust::xxh3::Xxh3;

use crate::error::IndexError;
use crate::model::{CellId, Control, Geometry, InstanceRef, Placement, Rep, Shape, TextItem};
use crate::query::CellItem;
use crate::reader::Index;

/// A fingerprint for every cell of `index`.
///
/// Each cell's own shapes, texts and placements are hashed one by one, the hashes sorted and then
/// hashed together, so the order they are stored in does not reach the result. A placement folds
/// in the fingerprint of the cell it places, which is why the whole subtree is covered.
///
/// `IndexError::CycleDetected` for a cell that reaches itself: its content is not well founded, so
/// it has no fingerprint, and a caller should fall back to whatever it would do without one. The
/// index refuses such a file when it is built, so this cannot be reached from one that opened - it
/// is here so that the recursion is bounded by something nearer than that promise.
pub fn fingerprints(index: &Index) -> Result<HashMap<CellId, u128>, IndexError> {
    let mut done: HashMap<CellId, u128> = HashMap::new();
    let mut open = Vec::new();
    for id in index.cells() {
        of(index, id, &mut done, &mut open)?;
    }
    Ok(done)
}

/// The fingerprint of one cell, computing its children first. `open` is the chain being computed,
/// so a cell that reaches itself is found rather than recursed into for ever.
fn of(
    index: &Index,
    id: CellId,
    done: &mut HashMap<CellId, u128>,
    open: &mut Vec<CellId>,
) -> Result<u128, IndexError> {
    if let Some(found) = done.get(&id) {
        return Ok(*found);
    }
    if open.contains(&id) {
        return Err(IndexError::CycleDetected(index.cell(id)?.name.to_string()));
    }
    open.push(id);

    // One hash per item, so the order they arrive in can be sorted away. The children are named,
    // and a child's fingerprint has to be in hand before its placement can be hashed, so the
    // items are gathered first and the recursion happens after the stream is closed.
    let mut items: Vec<u128> = Vec::new();
    let mut placements: Vec<InstanceRef> = Vec::new();
    index.cell_content_stream(id, &mut |item| {
        match item {
            CellItem::Shape(s) => items.push(shape_hash(s)),
            CellItem::Text(t) => items.push(text_hash(t)),
            CellItem::Instance(i) => placements.push(i.clone()),
        }
        Control::Continue
    })?;
    for instance in &placements {
        let child = index
            .cell_by_name(&instance.child)
            .ok_or_else(|| IndexError::UnknownCell(instance.child.clone()))?;
        let print = of(index, child, done, open)?;
        items.push(instance_hash(instance, print));
    }

    items.sort_unstable();
    let mut h = Xxh3::new();
    // Every item hash is sixteen bytes, so the sequence is already unambiguous and no test can
    // tell this line from its absence. It is here so that stays true if an item of some other
    // width is ever added, and it is honest about being belt and braces.
    h.update(&(items.len() as u64).to_le_bytes());
    for item in &items {
        h.update(&item.to_le_bytes());
    }
    let print = h.digest128();

    open.pop();
    done.insert(id, print);
    Ok(print)
}

/// Tags, so that two kinds of item cannot hash alike by holding the same bytes. As with the count
/// above, the field layouts differ enough today that no test can tell these from their absence;
/// they are what keeps that from being an accident.
const SHAPE: u8 = 1;
const TEXT: u8 = 2;
const INSTANCE: u8 = 3;
const RECT: u8 = 4;
const POLYGON: u8 = 5;
const GRID: u8 = 6;
const EXPLICIT: u8 = 7;

fn shape_hash(s: &Shape) -> u128 {
    let mut h = Xxh3::new();
    h.update(&[SHAPE]);
    layer(&mut h, s.key.layer, s.key.datatype);
    match &s.geometry {
        Geometry::Rect(r) => {
            h.update(&[RECT]);
            for v in [r.min.x, r.min.y, r.max.x, r.max.y] {
                h.update(&v.to_le_bytes());
            }
        }
        Geometry::Polygon(points) => {
            h.update(&[POLYGON]);
            h.update(&(points.len() as u64).to_le_bytes());
            for p in points {
                h.update(&p.x.to_le_bytes());
                h.update(&p.y.to_le_bytes());
            }
        }
    }
    rep(&mut h, s.rep.as_ref());
    h.digest128()
}

fn text_hash(t: &TextItem) -> u128 {
    let mut h = Xxh3::new();
    h.update(&[TEXT]);
    layer(&mut h, t.key.layer, t.key.datatype);
    h.update(&(t.string.len() as u64).to_le_bytes());
    h.update(t.string.as_bytes());
    h.update(&t.at.x.to_le_bytes());
    h.update(&t.at.y.to_le_bytes());
    rep(&mut h, t.rep.as_ref());
    h.digest128()
}

/// A placement, with the fingerprint of the cell it places in place of its name.
fn instance_hash(i: &InstanceRef, child: u128) -> u128 {
    let mut h = Xxh3::new();
    h.update(&[INSTANCE]);
    h.update(&child.to_le_bytes());
    let Placement {
        at,
        mirror_x,
        angle_deg,
        magnification,
    } = &i.placement;
    h.update(&at.x.to_le_bytes());
    h.update(&at.y.to_le_bytes());
    h.update(&[u8::from(*mirror_x)]);
    // The bits, not the value: two ways of writing one angle are two fingerprints, which is a
    // false negative and safe, where rounding them together could make two layouts one.
    h.update(&angle_deg.to_bits().to_le_bytes());
    h.update(&magnification.to_bits().to_le_bytes());
    rep(&mut h, i.rep.as_ref());
    h.digest128()
}

fn layer(h: &mut Xxh3, layer: u64, datatype: u64) {
    h.update(&layer.to_le_bytes());
    h.update(&datatype.to_le_bytes());
}

/// A repetition, by its fields. Crate-visible because [`crate::prune`] cancels placements by a
/// key of its own and a repetition has to hash there exactly as it does here, or two placements
/// that agree would not be seen to.
pub(crate) fn rep(h: &mut Xxh3, rep: Option<&Rep>) {
    match rep {
        None => h.update(&[0]),
        Some(Rep::Grid {
            cols,
            rows,
            col_step,
            row_step,
        }) => {
            h.update(&[GRID]);
            h.update(&cols.to_le_bytes());
            h.update(&rows.to_le_bytes());
            for p in [col_step, row_step] {
                h.update(&p.x.to_le_bytes());
                h.update(&p.y.to_le_bytes());
            }
        }
        Some(Rep::Explicit(offsets)) => {
            h.update(&[EXPLICIT]);
            h.update(&(offsets.len() as u64).to_le_bytes());
            for p in offsets {
                h.update(&p.x.to_le_bytes());
                h.update(&p.y.to_le_bytes());
            }
        }
    }
}
