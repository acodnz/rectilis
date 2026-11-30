// SPDX-License-Identifier: MIT OR Apache-2.0
//! The modal variables of §10 (Table 10-1).

use rectilis_geom::Point;

use crate::error::{OasisError, Result};
use crate::model::NameRef;
use crate::property::PropValue;
use crate::records::ReadOptions;
use crate::repetition::Repetition;

/// The per-call budget for the memory the parsed model takes (see `ReadOptions::max_model_bytes`):
/// everything the parser creates, fresh or reused, plus copies made of reused values and
/// resolved names. Reused copies and sizes known up front are charged before they are made, so
/// a hostile file stops at the limit instead of after it. The allowance is fixed when the budget
/// is made, from the raw length of the input.
#[derive(Clone, Debug)]
pub(crate) struct ModelBudget {
    limit: u64,
    used: u64,
}

impl ModelBudget {
    /// A budget of `base + per_input_byte * raw_len` bytes.
    pub(crate) fn new(base: u64, per_input_byte: u64, raw_len: u64) -> Self {
        Self {
            limit: base.saturating_add(per_input_byte.saturating_mul(raw_len)),
            used: 0,
        }
    }

    /// Fails when charging `bytes` more would pass the limit, without charging them: for a size
    /// known before the allocation is made.
    pub(crate) fn check(&self, bytes: u64, offset: u64) -> Result<()> {
        if self.used.saturating_add(bytes) > self.limit {
            return Err(OasisError::ModelTooLarge {
                offset,
                limit: self.limit,
            });
        }
        Ok(())
    }

    /// Charges `bytes` for a copy made for the record at `offset`.
    pub(crate) fn charge(&mut self, bytes: u64, offset: u64) -> Result<()> {
        let used = self.used.saturating_add(bytes);
        if used > self.limit {
            return Err(OasisError::ModelTooLarge {
                offset,
                limit: self.limit,
            });
        }
        self.used = used;
        Ok(())
    }
}

impl ModelBudget {
    pub(crate) fn used(&self) -> u64 {
        self.used
    }

    pub(crate) fn set_used(&mut self, used: u64) {
        self.used = used;
    }
}

impl Default for ModelBudget {
    fn default() -> Self {
        let o = ReadOptions::default();
        Self::new(o.max_model_bytes, o.model_bytes_per_input_byte, 0)
    }
}

/// Bytes a copy of `points` takes.
pub(crate) fn points_cost(points: &[Point]) -> u64 {
    (points.len() as u64).saturating_mul(std::mem::size_of::<Point>() as u64)
}

/// Bytes a copy of a repetition takes beyond its fixed size: only an explicit list has any.
pub(crate) fn repetition_cost(rep: &Repetition) -> u64 {
    match rep {
        Repetition::Explicit { offsets } => points_cost(offsets),
        _ => 0,
    }
}

/// Bytes a copy of a name takes.
pub(crate) fn name_cost(name: &NameRef) -> u64 {
    match name {
        NameRef::Name(s) => s.len() as u64,
        NameRef::Number(_) => 0,
    }
}

/// Bytes a copy of a property value list takes.
pub(crate) fn values_cost(values: &[PropValue]) -> u64 {
    values.iter().fold(0u64, |sum, v| {
        let heap = match v {
            PropValue::AString(s) | PropValue::NString(s) => s.len() as u64,
            PropValue::BString(b) => b.len() as u64,
            _ => 0,
        };
        sum.saturating_add(std::mem::size_of::<PropValue>() as u64)
            .saturating_add(heap)
    })
}

/// Every modal variable of §10. `None` is the undefined state; the six position variables are
/// never undefined (§10.1). Point lists are kept relative to their initial vertex, so a reused
/// list is placed at the new record's position.
#[derive(Clone, Debug, Default)]
#[doc(hidden)] // public only for integration tests
pub struct ModalState {
    pub(crate) repetition: Option<Repetition>,
    pub(crate) placement_x: i64,
    pub(crate) placement_y: i64,
    pub(crate) placement_cell: Option<NameRef>,
    pub(crate) layer: Option<u64>,
    pub(crate) datatype: Option<u64>,
    pub(crate) textlayer: Option<u64>,
    pub(crate) texttype: Option<u64>,
    pub(crate) text_x: i64,
    pub(crate) text_y: i64,
    pub(crate) text_string: Option<NameRef>,
    pub(crate) geometry_x: i64,
    pub(crate) geometry_y: i64,
    /// xy-mode: true for relative (§21).
    pub(crate) relative: bool,
    pub(crate) geometry_w: Option<u64>,
    pub(crate) geometry_h: Option<u64>,
    pub(crate) polygon_point_list: Option<Vec<Point>>,
    pub(crate) path_halfwidth: Option<u64>,
    pub(crate) path_point_list: Option<Vec<Point>>,
    /// Kept as resolved values, so a later scheme of 00 reuses the extension itself.
    pub(crate) path_start_extension: Option<i64>,
    pub(crate) path_end_extension: Option<i64>,
    pub(crate) ctrapezoid_type: Option<u8>,
    pub(crate) circle_radius: Option<u64>,
    pub(crate) last_property_name: Option<NameRef>,
    pub(crate) last_value_list: Option<Vec<PropValue>>,
    /// The S bit of the last property, which record 29 repeats with it (§31.2). Not a modal
    /// variable of Table 10-1; meaningful only while `last_property_name` is set.
    pub(crate) last_property_standard: bool,
    /// Not a modal variable: the copy budget of the whole parse, which `reset` keeps.
    pub(crate) budget: ModelBudget,
}

/// The part of a [`ModalState`] that decoding an element record twice would not leave the same.
/// Every other variable is assigned a value that the same record bytes produce again (or reused
/// from itself), so a second decode of a record that failed with `Truncated` re-establishes it.
/// What does not repeat is the relative-mode accumulation into the three position pairs
/// (`position` in `elements.rs`, the only `+=` on modal state) and the copy budget, which
/// charges every decode.
#[derive(Clone, Copy)]
pub(crate) struct ModalMark {
    positions: [i64; 6],
    budget_used: u64,
}

/// Which modal position pair a record's x and y use (§21.4).
#[derive(Clone, Copy, Debug)]
pub(crate) enum PositionKind {
    Placement,
    Text,
    Geometry,
}

impl ModalState {
    /// The state at the start of the file: everything undefined, positions 0, xy-mode absolute.
    pub fn new() -> Self {
        Self::default()
    }

    /// As [`ModalState::new`], with the copy budget of `opts` for an input of `raw_len` bytes
    /// (see `ReadOptions::max_model_bytes`).
    pub fn with_options(opts: &ReadOptions, raw_len: u64) -> Self {
        Self {
            budget: ModelBudget::new(
                opts.max_model_bytes,
                opts.model_bytes_per_input_byte,
                raw_len,
            ),
            ..Self::default()
        }
    }

    /// The reset of §10.1 and §21.2, made at the start of the file, at each CELL record and at
    /// each name record (CELLNAME, TEXTSTRING, PROPNAME, PROPSTRING, LAYERNAME and XNAME, §15
    /// to §19 and §32): every variable becomes undefined except the positions, which become 0,
    /// and xy-mode, which becomes absolute.
    pub fn reset(&mut self) {
        let budget = std::mem::take(&mut self.budget);
        *self = Self {
            budget,
            ..Self::default()
        };
    }

    /// XYRELATIVE (`true`) or XYABSOLUTE (`false`), records 16 and 15 (§21). This is the only
    /// route by which those records take effect; `read_element` does not accept them.
    pub fn set_xy_relative(&mut self, relative: bool) {
        self.relative = relative;
    }

    /// Remembers what [`rewind`](Self::rewind) needs to undo a decode that failed part-way.
    pub(crate) fn mark(&self) -> ModalMark {
        ModalMark {
            positions: [
                self.placement_x,
                self.placement_y,
                self.text_x,
                self.text_y,
                self.geometry_x,
                self.geometry_y,
            ],
            budget_used: self.budget.used(),
        }
    }

    /// Undoes the effect on position and budget of a decode begun at `mark`, so that decoding
    /// the same record again gives the result a single successful decode would have.
    pub(crate) fn rewind(&mut self, mark: ModalMark) {
        let [px, py, tx, ty, gx, gy] = mark.positions;
        self.placement_x = px;
        self.placement_y = py;
        self.text_x = tx;
        self.text_y = ty;
        self.geometry_x = gx;
        self.geometry_y = gy;
        self.budget.set_used(mark.budget_used);
    }

    pub(crate) fn position_mut(&mut self, kind: PositionKind) -> (&mut i64, &mut i64) {
        match kind {
            PositionKind::Placement => (&mut self.placement_x, &mut self.placement_y),
            PositionKind::Text => (&mut self.text_x, &mut self.text_y),
            PositionKind::Geometry => (&mut self.geometry_x, &mut self.geometry_y),
        }
    }
}

/// A modal slot read for reuse: charges `cost` before the copy is made.
pub(crate) fn reuse<T: Clone>(
    slot: &Option<T>,
    budget: &mut ModelBudget,
    cost: fn(&T) -> u64,
    variable: &'static str,
    offset: u64,
) -> Result<T> {
    let value = slot
        .as_ref()
        .ok_or(OasisError::ModalUnset { offset, variable })?;
    budget.charge(cost(value), offset)?;
    Ok(value.clone())
}

/// Like [`field`] for a variable whose value can be large: a value taken from the modal
/// variable is charged against the budget, and the variable is not rewritten with an equal
/// copy.
pub(crate) fn field_charged<T: Clone>(
    slot: &mut Option<T>,
    budget: &mut ModelBudget,
    cost: fn(&T) -> u64,
    present: bool,
    variable: &'static str,
    offset: u64,
    read: impl FnOnce() -> Result<T>,
) -> Result<T> {
    if present {
        let value = read()?;
        budget.charge(cost(&value), offset)?;
        *slot = Some(value.clone());
        Ok(value)
    } else {
        reuse(slot, budget, cost, variable, offset)
    }
}

/// The value of a modal variable, or `ModalUnset` at the record's `offset` when it is
/// undefined (§10.3).
pub(crate) fn need<T: Clone>(slot: &Option<T>, variable: &'static str, offset: u64) -> Result<T> {
    slot.clone()
        .ok_or(OasisError::ModalUnset { offset, variable })
}

/// A field that is either present in the record (read with `read`) or taken from its modal
/// variable; either way the modal variable then holds the value.
pub(crate) fn field<T: Clone>(
    slot: &mut Option<T>,
    present: bool,
    variable: &'static str,
    offset: u64,
    read: impl FnOnce() -> Result<T>,
) -> Result<T> {
    let value = if present {
        read()?
    } else {
        need(slot, variable, offset)?
    };
    *slot = Some(value.clone());
    Ok(value)
}
