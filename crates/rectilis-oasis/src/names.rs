// SPDX-License-Identifier: MIT OR Apache-2.0
//! The name tables of an OASIS file (§15 to §19 and §32): reference number to string, with the
//! numbering rules of the draft. [`NameTables`] is filled from [`NameEntry`] values, whether they
//! come from a whole-file scan (`parse_oasis`), from the table regions of a strict-mode file
//! (`read_strict_tables`) or from a caller that streams a file itself, and resolves the
//! reference numbers that elements and properties carry.
//!
//! Errors that name a table use `cellname`, `textstring`, `propname`, `propstring` and `xname`.

use std::collections::HashMap;

use crate::error::{OasisError, Result};
use crate::library::LayerName;
use crate::modal::ModelBudget;
use crate::model::{NameRef, Property};
use crate::property::{PropValue, S_BOUNDING_BOX, SBoundingBox, parse_s_bounding_box};

/// A name table that holds numbered strings. LAYERNAME (§19) is not numbered and is kept apart.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NameTable {
    /// CELLNAME (§15): the names of cells.
    CellName,
    /// TEXTSTRING (§16): the strings TEXT elements show.
    TextString,
    /// PROPNAME (§17): the names of properties.
    PropName,
    /// PROPSTRING (§18): the string values properties carry.
    PropString,
    /// XNAME (§32): application-defined names.
    XName,
}

/// One name record (§15 to §18, §32) with the PROPERTY records that follow it (§31.8).
#[derive(Clone, Debug, PartialEq)]
pub struct NameEntry {
    /// Which table the entry belongs to.
    pub table: NameTable,
    /// The explicit reference number of the numbered record forms, `None` for the implicit form.
    pub number: Option<u64>,
    /// The entry's string as the file holds it, which need not be valid UTF-8.
    pub bytes: Vec<u8>,
    /// Names and string values inside are still reference numbers where the file used them.
    pub properties: Vec<Property>,
    /// File offset of the record, or of its CBLOCK.
    pub offset: u64,
}

pub(crate) const CELLNAME: usize = 0;
pub(crate) const TEXTSTRING: usize = 1;
pub(crate) const PROPNAME: usize = 2;
pub(crate) const PROPSTRING: usize = 3;
pub(crate) const TABLE_NAMES: [&str; 5] =
    ["cellname", "textstring", "propname", "propstring", "xname"];

pub(crate) struct Entry {
    pub(crate) number: u64,
    pub(crate) offset: u64,
    pub(crate) bytes: Vec<u8>,
    pub(crate) props: Vec<(u64, Property)>,
    /// For each of `props`, the sequence number of the name record it followed, so that
    /// identical repeated records are checked one at a time (§15.5).
    pub(crate) record_of: Vec<u64>,
}

/// One name table (§15 to §18): reference number to string.
pub(crate) struct Table {
    kind: &'static str,
    pub(crate) entries: Vec<Entry>,
    pub(crate) by_number: HashMap<u64, usize>,
    pub(crate) by_name: HashMap<Vec<u8>, u64>,
    /// §15.5, §16.4 and §17.4 make one name under two numbers an error; §18.4 does not say so
    /// for property strings.
    unique_names: bool,
    /// `Some(true)` once a record with an explicit number was seen, `Some(false)` for implicit.
    explicit: Option<bool>,
    next: u64,
}

impl Table {
    pub(crate) fn new(kind: &'static str, unique_names: bool) -> Self {
        Self {
            kind,
            entries: Vec::new(),
            by_number: HashMap::new(),
            by_name: HashMap::new(),
            unique_names,
            explicit: None,
            next: 0,
        }
    }

    /// Defines an entry and returns its index. Repeating an identical definition returns the
    /// existing entry.
    pub(crate) fn define(
        &mut self,
        offset: u64,
        bytes: Vec<u8>,
        number: Option<u64>,
    ) -> Result<usize> {
        let explicit = number.is_some();
        match self.explicit {
            Some(mode) if mode != explicit => {
                return Err(OasisError::MixedNumbering {
                    offset,
                    table: self.kind,
                });
            }
            _ => self.explicit = Some(explicit),
        }
        let n = match number {
            Some(n) => n,
            None => {
                let n = self.next;
                self.next = n
                    .checked_add(1)
                    .ok_or(OasisError::IntegerOverflow { offset })?;
                n
            }
        };
        let conflict = OasisError::ConflictingName {
            offset,
            table: self.kind,
        };
        if let Some(&i) = self.by_number.get(&n) {
            return if self.entries[i].bytes == bytes {
                Ok(i)
            } else {
                Err(conflict)
            };
        }
        if self.unique_names && self.by_name.contains_key(&bytes) {
            return Err(conflict);
        }
        let i = self.entries.len();
        if self.unique_names {
            self.by_name.insert(bytes.clone(), n);
        }
        self.by_number.insert(n, i);
        self.entries.push(Entry {
            number: n,
            offset,
            bytes,
            props: Vec::new(),
            record_of: Vec::new(),
        });
        Ok(i)
    }

    pub(crate) fn get(&self, number: u64, offset: u64) -> Result<&Entry> {
        self.by_number
            .get(&number)
            .map(|&i| &self.entries[i])
            .ok_or(OasisError::UnknownReference {
                offset,
                table: self.kind,
                number,
            })
    }
}

/// The cellname, textstring, propname and propstring tables, the XNAME numbering check and the
/// LAYERNAME records of a file.
pub struct NameTables {
    /// Indexed by `CELLNAME`, `TEXTSTRING`, `PROPNAME`, `PROPSTRING`.
    pub(crate) tables: [Table; 4],
    /// XNAME (§32): only checked, never kept.
    xname: Table,
    /// Counts name records, to tell repeats of one definition apart.
    pub(crate) name_seq: u64,
    /// What the entries added so far cost, as `retained_bytes` reports.
    retained: u64,
    layers: Vec<LayerName>,
    pub(crate) layer_props: Vec<Vec<(u64, Property)>>,
}

impl Default for NameTables {
    fn default() -> Self {
        Self::new()
    }
}

impl NameTables {
    /// Five empty tables.
    pub fn new() -> Self {
        Self {
            tables: [
                Table::new(TABLE_NAMES[CELLNAME], true),
                Table::new(TABLE_NAMES[TEXTSTRING], true),
                Table::new(TABLE_NAMES[PROPNAME], true),
                Table::new(TABLE_NAMES[PROPSTRING], false),
            ],
            xname: Table::new("xname", false),
            name_seq: 0,
            retained: 0,
            layers: Vec::new(),
            layer_props: Vec::new(),
        }
    }

    /// Defines `e` and attaches its properties. Numbering is implicit or explicit for a whole
    /// table (`MixedNumbering`), and a number or a name defined twice with different content is
    /// `ConflictingName` (§15.5, §16.4, §17.4, §32.4); repeating an identical definition is
    /// harmless. Errors carry `e.offset`. The properties of an XNAME entry are dropped.
    pub fn add(&mut self, e: &NameEntry) -> Result<()> {
        let offsets = vec![e.offset; e.properties.len()];
        self.add_with_offsets(e, &offsets)
    }

    /// As [`add`](Self::add), with the file offset of each property record for the errors that
    /// name them. `prop_offsets` pairs with `e.properties`; a missing one is `e.offset`.
    pub(crate) fn add_with_offsets(&mut self, e: &NameEntry, prop_offsets: &[u64]) -> Result<()> {
        let t = match e.table {
            NameTable::CellName => CELLNAME,
            NameTable::TextString => TEXTSTRING,
            NameTable::PropName => PROPNAME,
            NameTable::PropString => PROPSTRING,
            NameTable::XName => {
                self.xname.define(e.offset, e.bytes.clone(), e.number)?;
                return Ok(());
            }
        };
        self.name_seq += 1;
        self.retained = self.retained.saturating_add(Self::entry_cost(e));
        let i = self.tables[t].define(e.offset, e.bytes.clone(), e.number)?;
        let entry = &mut self.tables[t].entries[i];
        for (k, p) in e.properties.iter().enumerate() {
            let at = prop_offsets.get(k).copied().unwrap_or(e.offset);
            entry.props.push((at, p.clone()));
            entry.record_of.push(self.name_seq);
        }
        Ok(())
    }

    /// What a name entry costs the model budget: the entry, the name held twice (in the entry and
    /// in the by-name index) and its properties.
    pub(crate) fn entry_cost(e: &NameEntry) -> u64 {
        let props = e.properties.iter().fold(0u64, |sum, p| {
            let fixed = (std::mem::size_of::<(u64, Property)>()
                + std::mem::size_of::<u64>()
                + p.values.len() * std::mem::size_of::<PropValue>()) as u64;
            sum.saturating_add(fixed)
                .saturating_add(crate::modal::name_cost(&p.name))
                .saturating_add(crate::modal::values_cost(&p.values))
        });
        ((std::mem::size_of::<Entry>() + 2 * e.bytes.len()) as u64).saturating_add(props)
    }

    /// What the entries added so far cost to hold, counted as the model budget counts them. The
    /// XNAME entries are not included; they are checked and dropped.
    pub fn retained_bytes(&self) -> u64 {
        self.retained
    }

    /// As [`add`](Self::add), then `ModelTooLarge` at the entry's offset if the tables now cost
    /// more than `limit` (see [`retained_bytes`](Self::retained_bytes)). The entry that crossed
    /// the limit has been added.
    pub fn add_within(&mut self, e: &NameEntry, limit: u64) -> Result<()> {
        self.add(e)?;
        if self.retained > limit {
            return Err(OasisError::ModelTooLarge {
                offset: e.offset,
                limit,
            });
        }
        Ok(())
    }

    /// What a LAYERNAME record costs the model budget.
    pub(crate) fn layer_cost(l: &LayerName) -> u64 {
        (std::mem::size_of::<LayerName>() + l.name.len()) as u64
    }

    /// Records a LAYERNAME (§19) with the properties that follow it.
    pub(crate) fn add_layer(&mut self, l: LayerName, props: Vec<(u64, Property)>) {
        self.name_seq += 1;
        self.layers.push(l);
        self.layer_props.push(props);
    }

    /// The LAYERNAME records in file order. Repeated records for one name stay separate (§19.5).
    pub fn layer_names(&self) -> &[LayerName] {
        &self.layers
    }

    /// The string a cell reference stands for; `offset` is reported if the number is unknown.
    pub fn cell_name(&self, r: &NameRef, offset: u64) -> Result<String> {
        resolved(&self.tables[CELLNAME], r, offset)
    }

    /// The string a text reference stands for; `offset` is reported if the number is unknown.
    pub fn text_string(&self, r: &NameRef, offset: u64) -> Result<String> {
        resolved(&self.tables[TEXTSTRING], r, offset)
    }

    /// `p` with its name and every string reference replaced by the string (a-string and
    /// n-string references need valid UTF-8; b-string references take the bytes).
    pub fn resolve_property(&self, p: &Property, offset: u64) -> Result<Property> {
        let mut p = p.clone();
        let mut unlimited = ModelBudget::new(u64::MAX, 0, 0);
        resolve_property(self, &mut unlimited, &mut p, offset)?;
        Ok(p)
    }

    /// Every CELLNAME in table order with the offset its `S_CELL_OFFSET` property gives (§15.3,
    /// A2-2.3). The value 0 marks a cell not defined in this file and is `None`. A name without
    /// the property is `InvalidValue`, reported at the CELLNAME record. Property names given as
    /// numbers need the propname table to be loaded.
    pub fn cell_offsets(&self) -> Result<Vec<(String, Option<u64>)>> {
        let mut out = Vec::with_capacity(self.tables[CELLNAME].entries.len());
        for e in &self.tables[CELLNAME].entries {
            let mut found = None;
            for (at, p) in &e.props {
                let name = match &p.name {
                    NameRef::Name(n) => n.clone(),
                    r @ NameRef::Number(_) => self.property_name(r, *at)?,
                };
                if name != "S_CELL_OFFSET" {
                    continue;
                }
                let value = match p.values.first() {
                    Some(PropValue::UInt(v)) => *v,
                    Some(PropValue::SInt(v)) if *v >= 0 => *v as u64,
                    _ => {
                        return Err(OasisError::InvalidValue {
                            offset: *at,
                            what: "S_CELL_OFFSET value",
                        });
                    }
                };
                found = Some(value);
                break;
            }
            let Some(value) = found else {
                return Err(OasisError::InvalidValue {
                    offset: e.offset,
                    what: "missing S_CELL_OFFSET",
                });
            };
            out.push((
                String::from_utf8_lossy(&e.bytes).into_owned(),
                (value != 0).then_some(value),
            ));
        }
        Ok(out)
    }

    /// Every CELLNAME in table order with the box its `S_BOUNDING_BOX` property gives (§15.3).
    /// A name without the property, with a malformed one, or whose property name is a number the
    /// propname table does not define is `None`.
    pub fn cell_bounding_boxes(&self) -> Vec<(String, Option<SBoundingBox>)> {
        self.tables[CELLNAME]
            .entries
            .iter()
            .map(|e| {
                let found = e.props.iter().find_map(|(at, p)| {
                    let name = match &p.name {
                        NameRef::Name(n) => n.clone(),
                        r @ NameRef::Number(_) => self.property_name(r, *at).ok()?,
                    };
                    (name == S_BOUNDING_BOX).then(|| {
                        let named = Property {
                            name: NameRef::Name(name),
                            ..p.clone()
                        };
                        parse_s_bounding_box(&named)
                    })
                });
                (
                    String::from_utf8_lossy(&e.bytes).into_owned(),
                    found.flatten(),
                )
            })
            .collect()
    }

    /// Every CELLNAME as (reference number, name), in table order.
    pub fn cell_names(&self) -> impl Iterator<Item = (u64, std::borrow::Cow<'_, str>)> {
        self.tables[CELLNAME]
            .entries
            .iter()
            .map(|e| (e.number, String::from_utf8_lossy(&e.bytes)))
    }

    /// Every TEXTSTRING as (reference number, string), in table order. A string that is not
    /// valid UTF-8 (the reader rejects those) would show as empty.
    pub fn text_strings(&self) -> impl Iterator<Item = (u64, &str)> {
        self.tables[TEXTSTRING]
            .entries
            .iter()
            .map(|e| (e.number, std::str::from_utf8(&e.bytes).unwrap_or("")))
    }

    /// Every PROPNAME as (reference number, name), in table order.
    pub fn prop_names(&self) -> impl Iterator<Item = (u64, std::borrow::Cow<'_, str>)> {
        self.tables[PROPNAME]
            .entries
            .iter()
            .map(|e| (e.number, String::from_utf8_lossy(&e.bytes)))
    }

    /// Every PROPSTRING as (reference number, bytes), in table order.
    pub fn prop_strings(&self) -> impl Iterator<Item = (u64, &[u8])> {
        self.tables[PROPSTRING]
            .entries
            .iter()
            .map(|e| (e.number, e.bytes.as_slice()))
    }

    fn property_name(&self, r: &NameRef, offset: u64) -> Result<String> {
        resolved(&self.tables[PROPNAME], r, offset)
    }
}

fn resolved(table: &Table, r: &NameRef, offset: u64) -> Result<String> {
    match r {
        NameRef::Name(s) => Ok(s.clone()),
        NameRef::Number(n) => {
            Ok(String::from_utf8_lossy(&table.get(*n, offset)?.bytes).into_owned())
        }
    }
}

/// Each resolved string is a copy of the table entry, charged before it is made.
pub(crate) fn resolve_name(
    table: &Table,
    budget: &mut ModelBudget,
    r: &mut NameRef,
    offset: u64,
) -> Result<()> {
    if let NameRef::Number(n) = *r {
        let e = table.get(n, offset)?;
        budget.charge(e.bytes.len() as u64, offset)?;
        *r = NameRef::Name(String::from_utf8_lossy(&e.bytes).into_owned());
    }
    Ok(())
}

/// Resolves the property name and every string reference in the value list to their string
/// forms: a-string and n-string references need valid UTF-8, b-string references take the bytes.
pub(crate) fn resolve_property(
    tables: &NameTables,
    budget: &mut ModelBudget,
    p: &mut Property,
    offset: u64,
) -> Result<()> {
    resolve_name(&tables.tables[PROPNAME], budget, &mut p.name, offset)?;
    for v in &mut p.values {
        let (n, kind) = match *v {
            PropValue::AStringRef(n) => (n, 0),
            PropValue::BStringRef(n) => (n, 1),
            PropValue::NStringRef(n) => (n, 2),
            _ => continue,
        };
        let entry = tables.tables[PROPSTRING].get(n, offset)?;
        budget.charge(entry.bytes.len() as u64, offset)?;
        let bytes = entry.bytes.clone();
        *v = if kind == 1 {
            PropValue::BString(bytes)
        } else {
            let s = String::from_utf8(bytes).map_err(|_| OasisError::InvalidValue {
                offset,
                what: "property string is not text",
            })?;
            if kind == 0 {
                PropValue::AString(s)
            } else {
                PropValue::NString(s)
            }
        };
    }
    Ok(())
}
