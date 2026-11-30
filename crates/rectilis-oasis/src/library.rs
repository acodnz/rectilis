// SPDX-License-Identifier: MIT OR Apache-2.0
//! Assembly of a whole OASIS file into an [`OasisLibrary`]: one pass over the records collects
//! the name tables (§15 to §19) and the cells (§20); after END every reference number is
//! resolved to its string, so forward references (§13.7) work and the result carries names only.
//!
//! Errors that name a table use `cellname`, `textstring`, `propname` and `propstring`, except
//! duplicate cell definitions, which use `cell` (§20.4).
//!
//! Where a record's properties go (§31.8):
//! - before the first CELL: [`OasisLibrary::properties`];
//! - after a CELL record: [`Cell::properties`]; after an element record: that element's own
//!   `properties`;
//! - after a CELLNAME record: [`Cell::name_properties`] of the cell that name resolves to
//!   (S_CELL_OFFSET and S_BOUNDING_BOX, §15.3), or [`OasisLibrary::name_table_properties`] when
//!   no CELL record defines that name (an external cell);
//! - after a TEXTSTRING, PROPNAME, PROPSTRING or LAYERNAME record:
//!   [`OasisLibrary::name_table_properties`], tagged with the table and the entry's string.
//!
//! A PROPERTY after XYABSOLUTE or XYRELATIVE attaches to whatever the XY record followed, the
//! preceding element or else the cell (the draft does not say).
//!
//! Limitations: XNAME and XELEMENT records (§32, §33) are read and their effect on modal state
//! and cell boundaries applied, but their content, and any properties attached to them, are
//! dropped.

use std::collections::HashSet;

use crate::error::{OasisError, Result};
use crate::modal::ModelBudget;
use crate::model::{Element, NameRef, Property};
use crate::names::{
    CELLNAME, NameTable, NameTables, PROPNAME, PROPSTRING, TABLE_NAMES, TEXTSTRING, resolve_name,
    resolve_property,
};
use crate::records::{CellRef, ReadOptions, TableOffsets};
use crate::stream::{OasisStream, StreamItem};

/// A LAYERNAME record (§19): a layer name with the number ranges it covers. Bounds are inclusive;
/// an open end is `u64::MAX`. `text` is true for record 12, where `layers` and `types` are the
/// textlayer and texttype ranges. Repeated records for one name stay separate entries, and their
/// union is the complete mapping (§19.5).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LayerName {
    /// The name the record gives.
    pub name: String,
    /// True for the text form, record 12, where the ranges are textlayer and texttype.
    pub text: bool,
    /// The inclusive layer range, an open end being `u64::MAX`.
    pub layers: (u64, u64),
    /// The inclusive datatype range, an open end being `u64::MAX`.
    pub types: (u64, u64),
}

/// A cell definition (§20) with every reference resolved.
#[derive(Clone, Debug, PartialEq)]
pub struct Cell {
    /// The cell's name, with any reference number already resolved.
    pub name: String,
    /// Its elements, in the order the file holds them.
    pub elements: Vec<Element>,
    /// Properties that follow the CELL record (§31.8).
    pub properties: Vec<Property>,
    /// Properties that follow this cell's CELLNAME record, such as S_CELL_OFFSET (§15.3).
    pub name_properties: Vec<Property>,
}

/// Properties attached to a name-table entry (§31.8) that is not a defined cell.
#[derive(Clone, Debug, PartialEq)]
pub struct TableProperties {
    /// `cellname` (only for a name no CELL defines), `textstring`, `propname`, `propstring` or
    /// `layername`.
    pub table: &'static str,
    /// The entry's string; a PROPSTRING entry that is not valid UTF-8 is shown lossily.
    pub name: String,
    /// The properties that follow the entry's record (§31.8).
    pub properties: Vec<Property>,
}

/// A whole OASIS file.
#[derive(Clone, Debug, PartialEq)]
pub struct OasisLibrary {
    /// The version string START carries (§13.2).
    pub version: String,
    /// Grid steps per micron (§13.3).
    pub unit: f64,
    /// The cells, in the order the file holds them.
    pub cells: Vec<Cell>,
    /// Every LAYERNAME record, kept as read rather than merged (§19.5).
    pub layer_names: Vec<LayerName>,
    /// File-level properties, those directly after START (§31.8).
    pub properties: Vec<Property>,
    /// Properties of name records other than defined cells' CELLNAMEs; see the module docs.
    pub name_table_properties: Vec<TableProperties>,
    /// From START, or from END when START says so.
    pub table_offsets: Option<TableOffsets>,
    /// Whether the file arrived gzip-wrapped and was inflated whole before reading.
    pub was_gzipped: bool,
}

impl OasisLibrary {
    /// Metres per database unit: 1e-6 / `unit` (§13.3 gives `unit` in grid steps per micron).
    pub fn meters_per_dbu(&self) -> f64 {
        1e-6 / self.unit
    }
}

const LAYERNAME: usize = 4;
const XNAME: usize = 5;

struct RawElement {
    offset: u64,
    element: Element,
    prop_offsets: Vec<u64>,
}

struct RawCell {
    name: NameRef,
    offset: u64,
    elements: Vec<RawElement>,
    props: Vec<(u64, Property)>,
}

/// What strict-mode tables need checked after END (§13.8, §13.10). Indexed like `TABLE_NAMES`,
/// then LAYERNAME and XNAME.
#[derive(Default)]
struct Strict {
    first: [Option<u64>; 6],
    stray: [Option<u64>; 6],
    closed: [bool; 6],
    open: Option<usize>,
    /// Offset of the first record that names a cell, text string or property name in place.
    inline: [Option<u64>; 3],
}

impl Strict {
    fn name_record(&mut self, table: usize, offset: u64) {
        if self.closed[table] {
            self.stray[table].get_or_insert(offset);
        } else {
            self.first[table].get_or_insert(offset);
        }
        if self.open != Some(table) {
            self.close();
            self.open = Some(table);
        }
    }

    fn close(&mut self) {
        if let Some(t) = self.open.take() {
            self.closed[t] = true;
        }
    }
}

/// Reads a whole OASIS file. See the module documentation for how properties are placed and
/// which records are dropped.
///
/// With several defects in one name or element group (a record and the PROPERTY records after
/// it) the reported error may not be the earliest by offset.
///
/// Element, XYABSOLUTE and XYRELATIVE records outside a cell, that is before the first CELL or
/// after a name record has ended the cell (§6.2, §20.3), are `InvalidValue`.
pub fn parse_oasis(bytes: &[u8], opts: &ReadOptions) -> Result<OasisLibrary> {
    let (mut stream, start) = OasisStream::open_whole(bytes, opts)?;
    let mut a = Assembler {
        tables: NameTables::new(),
        file_props: Vec::new(),
        cells: Vec::new(),
        strict: Strict::default(),
    };
    let mut offsets = None;
    while let Some(item) = stream.next()? {
        match item {
            StreamItem::End { table_offsets } => offsets = table_offsets,
            item => a.item(item, &mut stream)?,
        }
    }
    // Offsets in a gzip-wrapped file refer to the inflated bytes, which are not kept.
    let raw = (!start.was_gzipped).then_some(bytes);
    a.check_strict(offsets.as_ref(), raw)?;
    let budget = stream.budget_mut().clone();
    a.finish(
        budget,
        start.version,
        start.unit,
        offsets,
        start.was_gzipped,
    )
}

struct Assembler {
    tables: NameTables,
    file_props: Vec<(u64, Property)>,
    cells: Vec<RawCell>,
    strict: Strict,
}

impl Assembler {
    fn item(&mut self, item: StreamItem, stream: &mut OasisStream<'_>) -> Result<()> {
        let offset = stream.item_offset();
        match item {
            StreamItem::FileProperty(p) => {
                self.note_property(&p, offset);
                self.file_props.push((offset, p));
            }
            StreamItem::CellStart { cell, offset } => {
                let budget = stream.budget_mut();
                budget.charge(std::mem::size_of::<RawCell>() as u64, offset)?;
                self.strict.close();
                let name = match cell {
                    CellRef::Number(n) => NameRef::Number(n),
                    CellRef::Name(s) => {
                        budget.charge(s.len() as u64, offset)?;
                        self.strict.inline[CELLNAME].get_or_insert(offset);
                        NameRef::Name(s)
                    }
                };
                self.cells.push(RawCell {
                    name,
                    offset,
                    elements: Vec::new(),
                    props: Vec::new(),
                });
            }
            StreamItem::CellProperty(p) => {
                self.note_property(&p, offset);
                if let Some(c) = self.cells.last_mut() {
                    c.props.push((offset, p));
                }
            }
            StreamItem::Element(element) => {
                self.strict.close();
                stream
                    .budget_mut()
                    .charge(std::mem::size_of::<RawElement>() as u64, offset)?;
                match &element {
                    Element::Placement(p) if matches!(p.cell, NameRef::Name(_)) => {
                        self.strict.inline[CELLNAME].get_or_insert(offset);
                    }
                    Element::Text(t) if matches!(t.string, NameRef::Name(_)) => {
                        self.strict.inline[TEXTSTRING].get_or_insert(offset);
                    }
                    _ => {}
                }
                let prop_offsets = stream.property_offsets().to_vec();
                for (p, &at) in element.properties().iter().zip(&prop_offsets) {
                    self.note_property(p, at);
                }
                if let Some(c) = self.cells.last_mut() {
                    c.elements.push(RawElement {
                        offset,
                        element,
                        prop_offsets,
                    });
                }
            }
            StreamItem::CellEnd { .. } | StreamItem::End { .. } => {}
            StreamItem::Name(e) => {
                let t = match e.table {
                    NameTable::CellName => CELLNAME,
                    NameTable::TextString => TEXTSTRING,
                    NameTable::PropName => PROPNAME,
                    NameTable::PropString => PROPSTRING,
                    NameTable::XName => XNAME,
                };
                self.strict.name_record(t, e.offset);
                stream
                    .budget_mut()
                    .charge(NameTables::entry_cost(&e), e.offset)?;
                let prop_offsets = stream.property_offsets().to_vec();
                for (p, &at) in e.properties.iter().zip(&prop_offsets) {
                    self.note_property(p, at);
                }
                self.tables.add_with_offsets(&e, &prop_offsets)?;
            }
            StreamItem::LayerName(l, props) => {
                self.strict.name_record(LAYERNAME, offset);
                stream
                    .budget_mut()
                    .charge(NameTables::layer_cost(&l), offset)?;
                let prop_offsets = stream.property_offsets().to_vec();
                for (p, &at) in props.iter().zip(&prop_offsets) {
                    self.note_property(p, at);
                }
                self.tables
                    .add_layer(l, prop_offsets.into_iter().zip(props).collect());
            }
            StreamItem::Extension { xname, offset } => {
                if xname {
                    self.strict.name_record(XNAME, offset);
                } else {
                    self.strict.close();
                }
                if let Some(o) = stream.discarded_inline_property() {
                    self.strict.inline[PROPNAME].get_or_insert(o);
                }
            }
        }
        Ok(())
    }

    /// Notes a property whose name is given in place, which a strict propname table forbids.
    fn note_property(&mut self, p: &Property, offset: u64) {
        if matches!(p.name, NameRef::Name(_)) {
            self.strict.inline[PROPNAME].get_or_insert(offset);
        }
    }

    /// Strict-mode guarantees (§13.8, §13.10) for each table flagged strict with a nonzero
    /// offset: the table starts at its offset and is contiguous, and cells, text strings and
    /// property names are only referred to by number.
    fn check_strict(&self, offsets: Option<&TableOffsets>, raw: Option<&[u8]>) -> Result<()> {
        let Some(t) = offsets else {
            return Ok(());
        };
        let pairs = [
            t.cellname,
            t.textstring,
            t.propname,
            t.propstring,
            t.layername,
            t.xname,
        ];
        for (k, &(strict, at)) in pairs.iter().enumerate() {
            if !strict || at == 0 {
                continue;
            }
            // §13.8 holds for an empty table too, so this comes before the empty-table skip.
            if k < 3
                && let Some(o) = self.strict.inline[k]
            {
                return Err(OasisError::InvalidValue {
                    offset: o,
                    what: "name stored in place under a strict table",
                });
            }
            // A strict flag with no records is valid.
            let Some(first) = self.strict.first[k] else {
                continue;
            };
            // The offset may point at PAD records ahead of the first record (§13.8).
            if first < at || !only_pad(raw, at, first) {
                return Err(OasisError::InvalidValue {
                    offset: first,
                    what: "strict table not at its offset",
                });
            }
            if let Some(o) = self.strict.stray[k] {
                return Err(OasisError::InvalidValue {
                    offset: o,
                    what: "stray record of a strict table",
                });
            }
        }
        Ok(())
    }

    fn finish(
        mut self,
        mut budget: ModelBudget,
        version: String,
        unit: f64,
        table_offsets: Option<TableOffsets>,
        was_gzipped: bool,
    ) -> Result<OasisLibrary> {
        // Resolve the properties kept in the name tables first: S_CELL_OFFSET checks and the
        // output both need their names.
        for t in 0..4 {
            for i in 0..self.tables.tables[t].entries.len() {
                let mut props = std::mem::take(&mut self.tables.tables[t].entries[i].props);
                for (offset, p) in &mut props {
                    resolve_property(&self.tables, &mut budget, p, *offset)?;
                }
                self.tables.tables[t].entries[i].props = props;
            }
        }
        for i in 0..self.tables.layer_props.len() {
            let mut props = std::mem::take(&mut self.tables.layer_props[i]);
            for (offset, p) in &mut props {
                resolve_property(&self.tables, &mut budget, p, *offset)?;
            }
            self.tables.layer_props[i] = props;
        }
        for (offset, p) in &mut self.file_props {
            resolve_property(&self.tables, &mut budget, p, *offset)?;
        }
        // §15.5: at most one of each standard cell property after a CELLNAME record. Repeats of
        // an identical CELLNAME record are separate records.
        for e in &self.tables.tables[CELLNAME].entries {
            for wanted in ["S_CELL_OFFSET", "S_BOUNDING_BOX"] {
                let mut seen = HashSet::new();
                for ((offset, p), &seq) in e.props.iter().zip(&e.record_of) {
                    let hit = p.standard && matches!(&p.name, NameRef::Name(n) if n == wanted);
                    if hit && !seen.insert(seq) {
                        return Err(OasisError::InvalidValue {
                            offset: *offset,
                            what: "repeated standard cell property",
                        });
                    }
                }
            }
        }

        let mut cells = Vec::with_capacity(self.cells.len());
        let mut seen = HashSet::new();
        let mut defined = HashSet::new();
        for mut raw in std::mem::take(&mut self.cells) {
            resolve_name(
                &self.tables.tables[CELLNAME],
                &mut budget,
                &mut raw.name,
                raw.offset,
            )?;
            let NameRef::Name(name) = raw.name else {
                unreachable!("resolved above");
            };
            if !seen.insert(name.clone()) {
                return Err(OasisError::ConflictingName {
                    offset: raw.offset,
                    table: "cell",
                });
            }
            let mut elements = Vec::with_capacity(raw.elements.len());
            for mut re in raw.elements {
                resolve_element(&self.tables, &mut budget, &mut re)?;
                elements.push(re.element);
            }
            let mut properties = Vec::with_capacity(raw.props.len());
            for (offset, mut p) in raw.props {
                resolve_property(&self.tables, &mut budget, &mut p, offset)?;
                properties.push(p);
            }
            let mut name_properties = Vec::new();
            if let Some(&n) = self.tables.tables[CELLNAME].by_name.get(name.as_bytes())
                && let Some(&i) = self.tables.tables[CELLNAME].by_number.get(&n)
            {
                defined.insert(i);
                name_properties = self.tables.tables[CELLNAME].entries[i]
                    .props
                    .iter()
                    .map(|(_, p)| p.clone())
                    .collect();
            }
            cells.push(Cell {
                name,
                elements,
                properties,
                name_properties,
            });
        }

        let mut name_table_properties = Vec::new();
        for (t, table) in self.tables.tables.iter().enumerate() {
            for (i, e) in table.entries.iter().enumerate() {
                if e.props.is_empty() || (t == CELLNAME && defined.contains(&i)) {
                    continue;
                }
                name_table_properties.push(TableProperties {
                    table: TABLE_NAMES[t],
                    name: String::from_utf8_lossy(&e.bytes).into_owned(),
                    properties: e.props.iter().map(|(_, p)| p.clone()).collect(),
                });
            }
        }
        for (l, props) in self
            .tables
            .layer_names()
            .iter()
            .zip(&self.tables.layer_props)
        {
            if !props.is_empty() {
                name_table_properties.push(TableProperties {
                    table: "layername",
                    name: l.name.clone(),
                    properties: props.iter().map(|(_, p)| p.clone()).collect(),
                });
            }
        }
        Ok(OasisLibrary {
            version,
            unit,
            cells,
            layer_names: self.tables.layer_names().to_vec(),
            properties: self.file_props.into_iter().map(|(_, p)| p).collect(),
            name_table_properties,
            table_offsets,
            was_gzipped,
        })
    }
}

/// True when the file bytes from `from` to `to` are all PAD records (id 0). Not checkable
/// without the raw bytes, so then it passes.
fn only_pad(raw: Option<&[u8]>, from: u64, to: u64) -> bool {
    match raw {
        Some(b) => b
            .get(from as usize..to as usize)
            .is_some_and(|s| s.iter().all(|&x| x == 0)),
        None => true,
    }
}

fn resolve_element(
    tables: &NameTables,
    budget: &mut ModelBudget,
    re: &mut RawElement,
) -> Result<()> {
    let offset = re.offset;
    match &mut re.element {
        Element::Placement(p) => {
            resolve_name(&tables.tables[CELLNAME], budget, &mut p.cell, offset)?
        }
        Element::Text(t) => {
            resolve_name(&tables.tables[TEXTSTRING], budget, &mut t.string, offset)?
        }
        _ => {}
    }
    for (i, p) in re.element.properties_mut().iter_mut().enumerate() {
        let at = re.prop_offsets.get(i).copied().unwrap_or(offset);
        resolve_property(tables, budget, p, at)?;
    }
    Ok(())
}
