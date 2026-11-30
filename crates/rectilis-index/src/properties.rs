// SPDX-License-Identifier: MIT OR Apache-2.0
//! Properties: the names and values a layout attaches to its file, its cells and their elements.
//!
//! The index keeps them in two sections of their own, so a query that does not ask for them
//! reads nothing of them. `PropertyDir` holds a
//! [`PropertyDirRecord`](crate::format::PropertyDirRecord) per block, a cell's blocks together
//! and the cells by ascending id, then the file's own properties under [`FILE_PROPERTIES`]. A
//! cell whose properties pass `BLOCK_SPLIT_RAW` raw bytes has several blocks, each holding whole
//! entries in order; `PropertyData` holds the DEFLATE blocks the records point at. A shape, text
//! or instance that has properties carries a [`PropertyRef`]: its place among the elements its
//! cell delivered, in source order, shapes, texts and instances counted together.
//!
//! A block is a run of entries, each `owner, count` as varints (`owner` 0 is the cell itself,
//! `n + 1` the element with ref `n`, ascending) followed by `count` properties. A property is its
//! name's length and bytes, a value count and the values, each a tag byte (0 real, 1 unsigned,
//! 2 signed, 3 string, 4 bytes) and its body: an `f64`, a varint, a zigzag varint, or a length
//! and bytes.
//!
//! GDSII's numbered attributes are stored as OASIS stores them: a standard property named
//! [`S_GDS_PROPERTY`] whose values are the attribute number and the value's bytes
//! ([`rectilis_oasis::gds_property`] is the one mapping), so a property read from either format
//! can be written to either. GDSII text is Latin-1, one byte per char, both ways.
use std::collections::HashMap;

use crate::blocks::{BLOCK_SPLIT_RAW, DEFAULT_DECODE_BYTES, compress, inflate_within};
use crate::error::IndexError;
use crate::varint::{ByteReader, put_svarint, put_uvarint};

pub use rectilis_oasis::S_GDS_PROPERTY;

/// The cell id a [`PropertyDirRecord`](crate::format::PropertyDirRecord) of the file's own
/// properties is stored under.
pub const FILE_PROPERTIES: u32 = u32::MAX;

/// Which element of its cell a shape, text or instance is, for finding its properties with
/// [`crate::Index::properties`]: its place among the cell's elements in source order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PropertyRef(pub u32);

/// One value of a property.
#[derive(Clone, Debug, PartialEq)]
pub enum PropertyValue {
    /// A real number.
    Real(f64),
    /// An unsigned integer.
    UInt(u64),
    /// A signed integer.
    SInt(i64),
    /// Text (an OASIS a-string or n-string).
    String(String),
    /// Bytes that need not be text (an OASIS b-string, or a GDSII PROPVALUE).
    Bytes(Vec<u8>),
}

/// A named list of values.
#[derive(Clone, Debug, PartialEq)]
pub struct Property {
    /// The property's name; [`S_GDS_PROPERTY`] for a GDSII attribute.
    pub name: String,
    /// Its values, in order.
    pub values: Vec<PropertyValue>,
}

impl Property {
    /// The GDSII attribute number and value this property stands for, if it is an
    /// [`S_GDS_PROPERTY`] whose values GDSII can hold. Bytes are read as Latin-1, one char per
    /// byte, the inverse of [`rectilis_oasis::gds_property`]; text with a char above U+00FF has
    /// no GDSII form and is `None`.
    pub fn as_gds(&self) -> Option<(i16, String)> {
        if self.name != S_GDS_PROPERTY {
            return None;
        }
        let [number, value] = self.values.as_slice() else {
            return None;
        };
        let attr = match number {
            PropertyValue::UInt(n) => i16::try_from(*n).ok()?,
            PropertyValue::SInt(n) => i16::try_from(*n).ok()?,
            _ => return None,
        };
        let value = match value {
            PropertyValue::Bytes(b) => b.iter().copied().map(char::from).collect(),
            PropertyValue::String(s) if s.chars().all(|c| u8::try_from(c).is_ok()) => s.clone(),
            _ => return None,
        };
        Some((attr, value))
    }
}

/// A property as a source delivers it, before the names and strings it refers to by number are
/// resolved.
#[derive(Clone, Debug, PartialEq)]
pub struct RawProperty {
    /// The name, or the number of the PROPNAME record that holds it.
    pub name: RawName,
    /// The values; a string may be the number of a PROPSTRING record.
    pub values: Vec<RawValue>,
}

/// A name given in place or by a table number.
#[derive(Clone, Debug, PartialEq)]
pub enum RawName {
    /// In place.
    Name(String),
    /// A reference number.
    Number(u64),
}

/// A value given in place, or a string given by a PROPSTRING number.
#[derive(Clone, Debug, PartialEq)]
pub enum RawValue {
    /// In place.
    Value(PropertyValue),
    /// A reference number; `bytes` when the string is a b-string.
    StringRef {
        /// The PROPSTRING number.
        number: u64,
        /// The value is a b-string rather than text.
        bytes: bool,
    },
}

/// The PROPNAME and PROPSTRING tables of an OASIS file, by reference number.
#[derive(Clone, Debug, Default)]
pub struct PropertyTables {
    /// PROPNAME numbers and names.
    pub names: HashMap<u64, String>,
    /// PROPSTRING numbers and their bytes.
    pub strings: HashMap<u64, Vec<u8>>,
}

impl RawProperty {
    /// Resolves the references through `tables`; a number the tables do not hold is shown as
    /// `ref N`, as `rectilis info` shows one.
    pub fn resolve(&self, tables: &PropertyTables) -> Property {
        let name = match &self.name {
            RawName::Name(n) => n.clone(),
            RawName::Number(n) => tables
                .names
                .get(n)
                .cloned()
                .unwrap_or_else(|| format!("ref {n}")),
        };
        let values = self
            .values
            .iter()
            .map(|v| match v {
                RawValue::Value(v) => v.clone(),
                RawValue::StringRef { number, bytes } => match tables.strings.get(number) {
                    Some(b) if *bytes => PropertyValue::Bytes(b.clone()),
                    Some(b) => PropertyValue::String(String::from_utf8_lossy(b).into_owned()),
                    None => PropertyValue::String(format!("ref {number}")),
                },
            })
            .collect();
        Property { name, values }
    }

    /// Whether the property names anything by number.
    pub fn has_refs(&self) -> bool {
        matches!(self.name, RawName::Number(_))
            || self
                .values
                .iter()
                .any(|v| matches!(v, RawValue::StringRef { .. }))
    }
}

/// What one cell's block holds.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CellProperties {
    /// The cell's own properties.
    pub cell: Vec<Property>,
    /// Each element that has properties, by ascending ref.
    pub elements: Vec<(PropertyRef, Vec<Property>)>,
}

impl CellProperties {
    /// The properties of the element `r`; empty when it has none.
    pub fn element(&self, r: PropertyRef) -> &[Property] {
        self.elements
            .binary_search_by_key(&r, |(k, _)| *k)
            .map_or(&[], |at| &self.elements[at].1)
    }

    /// No property at all.
    pub fn is_empty(&self) -> bool {
        self.cell.is_empty() && self.elements.is_empty()
    }

    /// How many properties the block holds.
    pub fn count(&self) -> usize {
        self.cell.len() + self.elements.iter().map(|(_, p)| p.len()).sum::<usize>()
    }
}

fn put_bytes(out: &mut Vec<u8>, b: &[u8]) {
    put_uvarint(out, b.len() as u64);
    out.extend_from_slice(b);
}

fn put_list(out: &mut Vec<u8>, owner: u64, list: &[Property]) {
    put_uvarint(out, owner);
    put_uvarint(out, list.len() as u64);
    for p in list {
        put_bytes(out, p.name.as_bytes());
        put_uvarint(out, p.values.len() as u64);
        for v in &p.values {
            match v {
                PropertyValue::Real(r) => {
                    out.push(0);
                    out.extend_from_slice(&r.to_le_bytes());
                }
                PropertyValue::UInt(n) => {
                    out.push(1);
                    put_uvarint(out, *n);
                }
                PropertyValue::SInt(n) => {
                    out.push(2);
                    put_svarint(out, *n);
                }
                PropertyValue::String(s) => {
                    out.push(3);
                    put_bytes(out, s.as_bytes());
                }
                PropertyValue::Bytes(b) => {
                    out.push(4);
                    put_bytes(out, b);
                }
            }
        }
    }
}

/// One stored block: the compressed bytes, their raw length, the CRC32 of the stored bytes and
/// how many properties it holds.
#[derive(Clone, Debug, PartialEq)]
pub struct EncodedProperties {
    /// The compressed bytes.
    pub data: Vec<u8>,
    /// What they inflate to.
    pub raw_len: u32,
    /// A CRC32 over `data`.
    pub crc32: u32,
    /// How many properties the block holds.
    pub count: u32,
}

/// The blocks a cell's properties are stored as, each of whole entries and at most
/// `BLOCK_SPLIT_RAW` raw bytes unless one entry alone is bigger.
pub fn encode_blocks(p: &CellProperties) -> Vec<EncodedProperties> {
    let mut out = Vec::new();
    let mut raw = Vec::new();
    let mut count = 0usize;
    let mut close = |raw: &mut Vec<u8>, count: &mut usize| {
        if raw.is_empty() {
            return;
        }
        let (data, crc32) = compress(raw);
        out.push(EncodedProperties {
            data,
            raw_len: u32::try_from(raw.len()).unwrap_or(u32::MAX),
            crc32,
            count: u32::try_from(*count).unwrap_or(u32::MAX),
        });
        raw.clear();
        *count = 0;
    };
    let entries = (!p.cell.is_empty())
        .then_some((0, p.cell.as_slice()))
        .into_iter()
        .chain(
            p.elements
                .iter()
                .map(|(r, l)| (u64::from(r.0) + 1, l.as_slice())),
        );
    for (owner, list) in entries {
        let mut one = Vec::new();
        put_list(&mut one, owner, list);
        if !raw.is_empty() && (raw.len() + one.len()) as u64 > BLOCK_SPLIT_RAW {
            close(&mut raw, &mut count);
        }
        raw.extend_from_slice(&one);
        count += list.len();
    }
    close(&mut raw, &mut count);
    out
}

fn read_string(r: &mut ByteReader) -> Result<Vec<u8>, IndexError> {
    let n = r.count()?;
    Ok(r.bytes(n)?.to_vec())
}

/// Decodes a block's raw bytes.
pub fn decode(raw: &[u8]) -> Result<CellProperties, IndexError> {
    let mut r = ByteReader::new(raw);
    let mut out = CellProperties::default();
    let mut last: Option<u64> = None;
    while r.remaining() > 0 {
        let owner = r.uvarint()?;
        if last.is_some_and(|l| owner <= l) {
            return Err(r.corrupt("property owners out of order"));
        }
        last = Some(owner);
        let count = r.count()?;
        let mut list = Vec::with_capacity(count.min(r.remaining()));
        for _ in 0..count {
            let name = String::from_utf8(read_string(&mut r)?)
                .map_err(|_| r.corrupt("property name is not UTF-8"))?;
            let n = r.count()?;
            let mut values = Vec::with_capacity(n.min(r.remaining()));
            for _ in 0..n {
                values.push(match r.u8()? {
                    0 => PropertyValue::Real(r.f64()?),
                    1 => PropertyValue::UInt(r.uvarint()?),
                    2 => PropertyValue::SInt(r.svarint()?),
                    3 => PropertyValue::String(
                        String::from_utf8(read_string(&mut r)?)
                            .map_err(|_| r.corrupt("property string is not UTF-8"))?,
                    ),
                    4 => PropertyValue::Bytes(read_string(&mut r)?),
                    _ => return Err(r.corrupt("property value tag")),
                });
            }
            list.push(Property { name, values });
        }
        match owner {
            0 => out.cell = list,
            n => {
                let at = u32::try_from(n - 1).map_err(|_| r.corrupt("property owner"))?;
                out.elements.push((PropertyRef(at), list));
            }
        }
    }
    Ok(out)
}

/// Verifies and inflates a stored block, then decodes it.
pub fn decode_block(data: &[u8], raw_len: u32, crc32: u32) -> Result<CellProperties, IndexError> {
    decode(&inflate_within(data, raw_len, crc32, DEFAULT_DECODE_BYTES)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_block_round_trips() {
        let p = CellProperties {
            cell: vec![Property {
                name: "owner".into(),
                values: vec![PropertyValue::String("me".into())],
            }],
            elements: vec![
                (
                    PropertyRef(0),
                    vec![Property {
                        name: S_GDS_PROPERTY.into(),
                        values: vec![PropertyValue::UInt(1), PropertyValue::Bytes(vec![0xe9])],
                    }],
                ),
                (
                    PropertyRef(7),
                    vec![Property {
                        name: "w".into(),
                        values: vec![
                            PropertyValue::Real(0.5),
                            PropertyValue::SInt(-3),
                            PropertyValue::UInt(9),
                            PropertyValue::Bytes(vec![0, 255]),
                        ],
                    }],
                ),
            ],
        };
        let blocks = encode_blocks(&p);
        assert_eq!(blocks.len(), 1);
        let b = &blocks[0];
        assert_eq!(b.count, 3);
        assert_eq!(decode_block(&b.data, b.raw_len, b.crc32).unwrap(), p);
        assert_eq!(p.element(PropertyRef(7)).len(), 1);
        assert!(p.element(PropertyRef(3)).is_empty());
        assert_eq!(p.count(), 3);
        assert_eq!(p.elements[0].1[0].as_gds(), Some((1, "\u{e9}".to_string())));
    }
}
