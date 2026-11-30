// SPDX-License-Identifier: MIT OR Apache-2.0
use rectilis_geom::{Point, Rect};

use crate::cursor::Cursor;
use crate::error::{OasisError, Result};
use crate::model::{NameRef, Property};

/// One element of a property value list (§7.8). String references are table numbers, resolved
/// later.
#[derive(Clone, Debug, PartialEq)]
pub enum PropValue {
    /// A real, of any of the format's seven real types (types 0 to 7).
    Real(f64),
    /// An unsigned integer (type 8).
    UInt(u64),
    /// A signed integer (type 9).
    SInt(i64),
    /// An a-string, held in place (type 10).
    AString(String),
    /// A b-string, held in place; its bytes need not be valid UTF-8 (type 11).
    BString(Vec<u8>),
    /// An n-string, held in place (type 12).
    NString(String),
    /// A reference to an a-string in the PROPSTRING table (type 13).
    AStringRef(u64),
    /// A reference to a b-string in the PROPSTRING table (type 14).
    BStringRef(u64),
    /// A reference to an n-string in the PROPSTRING table (type 15).
    NStringRef(u64),
}

/// Reads a property value (§7.8.1). Types above 15 are `InvalidValue` at the type number.
#[doc(hidden)] // public only for integration tests
pub fn read_prop_value(c: &mut Cursor) -> Result<PropValue> {
    let start = c.offset();
    let kind = c.uint()?;
    Ok(match kind {
        0..=7 => PropValue::Real(c.real_body(kind, start)?),
        8 => PropValue::UInt(c.uint()?),
        9 => PropValue::SInt(c.sint()?),
        10 => PropValue::AString(c.astring()?),
        11 => PropValue::BString(c.bstring()?.to_vec()),
        12 => PropValue::NString(c.nstring()?),
        13 => PropValue::AStringRef(c.uint()?),
        14 => PropValue::BStringRef(c.uint()?),
        15 => PropValue::NStringRef(c.uint()?),
        _ => {
            return Err(OasisError::InvalidValue {
                offset: start,
                what: "property value type",
            });
        }
    })
}

/// The standard property name of a cell's bounding box (§15.3).
pub const S_BOUNDING_BOX: &str = "S_BOUNDING_BOX";

/// Flag bit of `S_BOUNDING_BOX`: the cell has no geometry.
const FLAG_EMPTY: u64 = 2;
/// Flag bit of `S_BOUNDING_BOX`: the writer did not compute the box.
const FLAG_UNKNOWN: u64 = 1;

/// What an `S_BOUNDING_BOX` property says about a cell (§15.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SBoundingBox {
    /// The extent of everything in the cell, placements included; edges are inclusive, as in
    /// [`Rect`], so the property's width is `max.x - min.x`.
    Known(Rect),
    /// The cell has no geometry.
    Empty,
    /// The writer left the box out.
    Unknown,
}

/// The `S_BOUNDING_BOX` property for `b`: the flags, then x, y, width and height. An empty or
/// unknown box carries the four numbers as zeros, as writers in the field do, so the value list
/// is always five long.
pub fn s_bounding_box(b: &SBoundingBox) -> Property {
    let (flags, r) = match b {
        SBoundingBox::Known(r) => (0, *r),
        SBoundingBox::Empty => (
            FLAG_EMPTY,
            Rect {
                min: Point::new(0, 0),
                max: Point::new(0, 0),
            },
        ),
        SBoundingBox::Unknown => (
            FLAG_UNKNOWN,
            Rect {
                min: Point::new(0, 0),
                max: Point::new(0, 0),
            },
        ),
    };
    Property {
        name: NameRef::Name(S_BOUNDING_BOX.to_string()),
        values: vec![
            PropValue::UInt(flags),
            PropValue::SInt(r.min.x),
            PropValue::SInt(r.min.y),
            PropValue::UInt(r.width()),
            PropValue::UInt(r.height()),
        ],
        standard: true,
    }
}

/// The box a property gives, or `None` if it is not an `S_BOUNDING_BOX` by name or its values do
/// not fit §15.3: five values, known flags with at most one state bit, whole numbers, and a box
/// that stays inside `i64`. The state of an empty or unknown box ignores its four numbers.
pub fn parse_s_bounding_box(p: &Property) -> Option<SBoundingBox> {
    match &p.name {
        NameRef::Name(n) if n == S_BOUNDING_BOX => {}
        _ => return None,
    }
    let [flags, x, y, w, h] = p.values.as_slice() else {
        return None;
    };
    let PropValue::UInt(flags) = flags else {
        return None;
    };
    match *flags {
        FLAG_EMPTY => return Some(SBoundingBox::Empty),
        FLAG_UNKNOWN => return Some(SBoundingBox::Unknown),
        0 => {}
        _ => return None,
    }
    let signed = |v: &PropValue| match v {
        PropValue::SInt(v) => Some(*v),
        PropValue::UInt(v) => i64::try_from(*v).ok(),
        _ => None,
    };
    let size = |v: &PropValue| match v {
        PropValue::UInt(v) => i64::try_from(*v).ok(),
        PropValue::SInt(v) if *v >= 0 => Some(*v),
        _ => None,
    };
    let (x, y) = (signed(x)?, signed(y)?);
    Some(SBoundingBox::Known(Rect {
        min: Point::new(x, y),
        max: Point::new(x.checked_add(size(w)?)?, y.checked_add(size(h)?)?),
    }))
}
