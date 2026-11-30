// SPDX-License-Identifier: MIT OR Apache-2.0
//! Element-level reading of an OASIS file: [`OasisStream`] yields the file as a sequence of
//! [`StreamItem`] values, one cell at a time and one element at a time, without building the
//! whole model. Also here: [`probe`], which reads only START and END, and
//! [`read_strict_tables`], which reads only the table regions of a strict-mode file (§13.8) so a
//! cell can then be found through its `S_CELL_OFFSET` (§15.3).
//!
//! Where a PROPERTY record goes (§31.8) decides how it is delivered:
//! - after START and after a CELL record each one is its own item ([`StreamItem::FileProperty`],
//!   [`StreamItem::CellProperty`]);
//! - after an element, a name record or a LAYERNAME record the stream reads ahead and the
//!   properties come inside that item;
//! - after XNAME and XELEMENT (§32, §33) they are read, so that the modal state they set is
//!   right, and dropped.
//!
//! An XYABSOLUTE or XYRELATIVE record between an element and its PROPERTY records does not break
//! the attachment (the draft does not say, so the reader keeps the property with the element).
//! XYABSOLUTE and XYRELATIVE are applied and not reported.

use std::collections::VecDeque;
use std::io::Read;

use flate2::read::MultiGzDecoder;

use crate::cursor::Cursor;
use crate::elements::{read_element, read_property};
use crate::error::{OasisError, Result};
use crate::library::LayerName;
use crate::modal::{ModalState, ModelBudget};
use crate::model::{Element, NameRef, Property};
use crate::names::{NameEntry, NameTable, NameTables, Table};
use crate::records::{
    Body, CellRef, Interval, ReadOptions, RecordReader, StartInfo, TableOffsets, read_table_offsets,
};

/// One thing read from the file, in file order.
#[derive(Debug)]
pub enum StreamItem {
    /// A CELL record (§20). `offset` is the record's file offset (that of its CBLOCK if it were
    /// inside one, which the reader refuses).
    CellStart {
        /// Which cell, by name or by reference number.
        cell: CellRef,
        /// The record's file offset.
        offset: u64,
    },
    /// An element (§22 to §34) with the PROPERTY records that follow it. Names stay
    /// [`NameRef::Number`] where the file used numbers; [`NameTables`] resolves them.
    Element(Element),
    /// A PROPERTY directly after a CELL record.
    CellProperty(Property),
    /// The cell ends. `end` is the file offset of the record that ends it (the next CELL,
    /// name record or END), or of the CBLOCK holding that record when it sits inside one, so in that
    /// case it is only a lower bound on where the cell's bytes end.
    CellEnd {
        /// Where the cell's bytes end, or a lower bound on it when the next
        /// record sits inside a CBLOCK.
        end: u64,
    },
    /// CELLNAME, TEXTSTRING, PROPNAME or PROPSTRING (§15 to §18) with its properties.
    Name(NameEntry),
    /// LAYERNAME (§19) with its properties.
    LayerName(LayerName, Vec<Property>),
    /// A PROPERTY directly after START.
    FileProperty(Property),
    /// XNAME (`xname`) or XELEMENT (§32, §33), whose content is dropped. `offset` is the
    /// record's file offset.
    Extension {
        /// True for XNAME, false for XELEMENT.
        xname: bool,
        /// The record's file offset.
        offset: u64,
    },
    /// END. `table_offsets` are those of START, or of END when START says so.
    End {
        /// The table offsets, from START or from END when START says so.
        table_offsets: Option<TableOffsets>,
    },
}

/// Which records the stream covers.
#[derive(Clone, Copy)]
enum Mode {
    /// The whole file, from after START to END.
    Whole,
    /// One cell, starting at a CELL record.
    Cell,
    /// A run of records whose ids lie in the range (one name table).
    Table(u64, u64),
}

/// Where a PROPERTY that is not attached to anything read ahead goes.
#[derive(Clone, Copy)]
enum Lone {
    File,
    Cell,
}

/// A record decoded without modal-variable help, or marked as an element to decode.
enum Raw {
    Element,
    Name(NameEntry),
    Layer(LayerName),
    Cell(CellRef),
    XName,
    XElement,
    Property(Property),
    Xy,
}

/// A forward reader of the elements of an OASIS file. See the module documentation for how
/// properties are delivered.
///
/// The model budget (`ReadOptions::max_model_bytes` plus `model_bytes_per_input_byte` per input
/// byte) resets after every item, so it bounds one element and its properties, not the file; the
/// caller bounds what it keeps.
///
/// A CBLOCK is inflated lazily (see `RecordReader::grow`), so an error in the deflate data of a
/// CBLOCK is reported when the stream reaches the part that is bad. A consumer can therefore
/// receive elements from the start of a CBLOCK before the error for a later part of the same
/// CBLOCK. After any error the stream is finished and returns `None`.
pub struct OasisStream<'a> {
    reader: RecordReader<'a>,
    modal: ModalState,
    /// XNAME (§32): numbering and conflicts are checked here, the content is dropped.
    xname: Table,
    /// Charges what the stream itself keeps (the XNAME table); never reset.
    retained: ModelBudget,
    mode: Mode,
    reset_budget: bool,
    cell_open: bool,
    /// Whether the first record has been checked (`Cell` and `Table` modes).
    started: bool,
    finished: bool,
    first_offset: u64,
    lone: Lone,
    item_offset: u64,
    prop_offsets: Vec<u64>,
    discarded_inline_prop: Option<u64>,
    queued: VecDeque<StreamItem>,
}

impl<'a> OasisStream<'a> {
    /// Checks the magic bytes and START (§6.4, §13) and positions the stream after START. A
    /// gzip-wrapped input is inflated whole first, within the inflation cap.
    pub fn open(bytes: &'a [u8], opts: &ReadOptions) -> Result<(Self, StartInfo)> {
        Self::open_with(bytes, opts, true)
    }

    /// As [`open`](Self::open), but the model budget accumulates over the whole file, as
    /// `parse_oasis` needs.
    pub(crate) fn open_whole(bytes: &'a [u8], opts: &ReadOptions) -> Result<(Self, StartInfo)> {
        Self::open_with(bytes, opts, false)
    }

    fn open_with(bytes: &'a [u8], opts: &ReadOptions, reset: bool) -> Result<(Self, StartInfo)> {
        let (reader, start) = RecordReader::new(bytes, *opts)?;
        let modal = ModalState::with_options(opts, bytes.len() as u64);
        let retained = retained_budget(opts, bytes);
        Ok((
            Self::make(reader, modal, retained, Mode::Whole, 0, reset),
            start,
        ))
    }

    /// The cell whose CELL record starts at `offset` of a strict-mode file (the value of its
    /// `S_CELL_OFFSET`, §15.3). Yields `CellStart`, the cell's items, `CellEnd`, then `None`;
    /// the cell ends before the next CELL, name or END record. A gzip-wrapped input is
    /// `NoRandomAccess`; `offset` 0 (an external cell) is `InvalidValue`, and so is an offset at
    /// which no CELL record starts. The reader cannot tell whether `offset` lies inside a CBLOCK;
    /// bytes there decode as garbage and usually fail at the first record. Use
    /// [`cell_at_named`](Self::cell_at_named) to also check the cell's name.
    pub fn cell_at(bytes: &'a [u8], offset: u64, opts: &ReadOptions) -> Result<Self> {
        if bytes.starts_with(&[0x1F, 0x8B]) {
            return Err(OasisError::NoRandomAccess);
        }
        if offset == 0 {
            return Err(OasisError::InvalidValue {
                offset,
                what: "cell offset",
            });
        }
        let reader = RecordReader::at(bytes, offset, *opts)?;
        let modal = ModalState::with_options(opts, bytes.len() as u64);
        let retained = retained_budget(opts, bytes);
        Ok(Self::make(
            reader,
            modal,
            retained,
            Mode::Cell,
            offset,
            true,
        ))
    }

    /// As [`cell_at`](Self::cell_at), and the CELL record found must define the cell called
    /// `name`, with a reference number resolved through `tables`; another name is
    /// `InvalidValue`. The first item, `CellStart`, is read here and yielded by the first call
    /// to `next`.
    pub fn cell_at_named(
        bytes: &'a [u8],
        offset: u64,
        name: &str,
        tables: &NameTables,
        opts: &ReadOptions,
    ) -> Result<Self> {
        let mut stream = Self::cell_at(bytes, offset, opts)?;
        let item = stream.next()?;
        let Some(StreamItem::CellStart { cell, offset: at }) = &item else {
            return Err(OasisError::InvalidValue {
                offset,
                what: "offset is not a CELL record",
            });
        };
        let r = match cell {
            CellRef::Number(n) => NameRef::Number(*n),
            CellRef::Name(s) => NameRef::Name(s.clone()),
        };
        if tables.cell_name(&r, *at)? != name {
            return Err(OasisError::InvalidValue {
                offset: *at,
                what: "cell at offset has another name",
            });
        }
        stream.queued.extend(item);
        Ok(stream)
    }

    /// The name table run that starts at `offset`, with ids in `lo..=hi`.
    fn table_at(
        bytes: &'a [u8],
        offset: u64,
        lo: u64,
        hi: u64,
        opts: &ReadOptions,
    ) -> Result<Self> {
        let reader = RecordReader::at(bytes, offset, *opts)?;
        let modal = ModalState::with_options(opts, bytes.len() as u64);
        let retained = retained_budget(opts, bytes);
        Ok(Self::make(
            reader,
            modal,
            retained,
            Mode::Table(lo, hi),
            offset,
            false,
        ))
    }

    fn make(
        reader: RecordReader<'a>,
        modal: ModalState,
        retained: ModelBudget,
        mode: Mode,
        first_offset: u64,
        reset_budget: bool,
    ) -> Self {
        Self {
            reader,
            modal,
            xname: Table::new("xname", false),
            retained,
            mode,
            reset_budget,
            cell_open: false,
            started: matches!(mode, Mode::Whole),
            finished: false,
            first_offset,
            lone: Lone::File,
            item_offset: 0,
            prop_offsets: Vec::new(),
            discarded_inline_prop: None,
            queued: VecDeque::new(),
        }
    }

    /// True once the stream has opened a CBLOCK (§35).
    pub fn cblock_seen(&self) -> bool {
        self.reader.cblock_seen()
    }

    /// File offset of the next unread byte (that of the open CBLOCK while inside one).
    pub fn offset(&self) -> u64 {
        self.reader.position()
    }

    /// The next item, or `None` at the end of the file (after `End`), of the cell, or of the
    /// table run.
    // Not an `Iterator`: kept symmetrical with `RecordReader::next`.
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> Result<Option<StreamItem>> {
        if let Some(item) = self.queued.pop_front() {
            return Ok(Some(item));
        }
        if self.finished {
            return Ok(None);
        }
        let item = match self.step() {
            Ok(item) => item,
            Err(e) => {
                self.finished = true;
                return Err(e);
            }
        };
        if self.reset_budget {
            self.modal.budget.set_used(0);
        }
        Ok(item)
    }

    /// The file offset of the record that began the item just returned.
    pub(crate) fn item_offset(&self) -> u64 {
        self.item_offset
    }

    /// The file offsets of the PROPERTY records inside the item just returned, in order.
    pub(crate) fn property_offsets(&self) -> &[u64] {
        &self.prop_offsets
    }

    /// The offset of the first property named in place that followed an XNAME or XELEMENT
    /// record in the item just returned. Such properties are dropped, but strict mode forbids
    /// the in-place name (§13.8).
    pub(crate) fn discarded_inline_property(&self) -> Option<u64> {
        self.discarded_inline_prop
    }

    /// The model budget, which the caller may charge for what it keeps.
    pub(crate) fn budget_mut(&mut self) -> &mut ModelBudget {
        &mut self.modal.budget
    }

    fn step(&mut self) -> Result<Option<StreamItem>> {
        self.prop_offsets.clear();
        self.discarded_inline_prop = None;
        loop {
            let id = self.reader.peek_id()?;
            if self.cell_open && ends_cell(id) {
                self.cell_open = false;
                let end = if id.is_none() {
                    self.reader.end_offset()
                } else {
                    self.reader.position()
                };
                if matches!(self.mode, Mode::Cell) {
                    self.finished = true;
                }
                self.item_offset = end;
                return Ok(Some(StreamItem::CellEnd { end }));
            }
            match self.mode {
                Mode::Whole => {}
                Mode::Cell => {
                    if !self.started && !matches!(id, Some(13 | 14)) {
                        return Err(OasisError::InvalidValue {
                            offset: self.first_offset,
                            what: "offset is not a CELL record",
                        });
                    }
                }
                Mode::Table(lo, hi) => {
                    if !matches!(id, Some(i) if (lo..=hi).contains(&i)) {
                        if !self.started {
                            return Err(OasisError::InvalidValue {
                                offset: self.first_offset,
                                what: "strict table not at its offset",
                            });
                        }
                        self.finished = true;
                        return Ok(None);
                    }
                }
            }
            self.started = true;
            if id.is_none() {
                self.finished = true;
                self.item_offset = self.reader.end_offset();
                return Ok(Some(StreamItem::End {
                    table_offsets: self.reader.table_offsets().copied(),
                }));
            }
            let (id, offset, raw) = self.read_record()?;
            self.item_offset = offset;
            let item = match raw {
                Raw::Xy => continue,
                Raw::Element => {
                    if !self.cell_open {
                        return Err(not_in_cell(offset));
                    }
                    let mut element = self.decode_element(id, offset)?;
                    let props = self.collect_properties(true, false)?;
                    *element.properties_mut() = props;
                    StreamItem::Element(element)
                }
                Raw::Name(mut entry) => {
                    entry.properties = self.collect_properties(false, false)?;
                    StreamItem::Name(entry)
                }
                Raw::Layer(l) => StreamItem::LayerName(l, self.collect_properties(false, false)?),
                Raw::XName => {
                    self.collect_properties(false, true)?;
                    StreamItem::Extension {
                        xname: true,
                        offset,
                    }
                }
                Raw::XElement => {
                    self.collect_properties(true, true)?;
                    StreamItem::Extension {
                        xname: false,
                        offset,
                    }
                }
                Raw::Cell(cell) => {
                    self.cell_open = true;
                    self.lone = Lone::Cell;
                    StreamItem::CellStart { cell, offset }
                }
                Raw::Property(p) => {
                    self.prop_offsets.push(offset);
                    match self.lone {
                        Lone::File => StreamItem::FileProperty(p),
                        Lone::Cell => StreamItem::CellProperty(p),
                    }
                }
            };
            return Ok(Some(item));
        }
    }

    /// Reads the next record. Everything but an element is decoded here; an element is left
    /// pending for `decode_element`.
    fn read_record(&mut self) -> Result<(u64, u64, Raw)> {
        let Some(rec) = self.reader.next()? else {
            return Err(OasisError::Truncated {
                offset: self.reader.position(),
            });
        };
        let (id, offset) = (rec.id, rec.offset);
        let cell_open = self.cell_open;
        let raw = match rec.body {
            Body::Element { .. } => Raw::Element,
            Body::CellName { name, number } => {
                self.modal.reset();
                name_entry(NameTable::CellName, number, name.into_bytes(), offset)
            }
            Body::TextString { text, number } => {
                self.modal.reset();
                name_entry(NameTable::TextString, number, text.into_bytes(), offset)
            }
            Body::PropName { name, number } => {
                self.modal.reset();
                name_entry(NameTable::PropName, number, name.into_bytes(), offset)
            }
            Body::PropString { value, number } => {
                self.modal.reset();
                name_entry(NameTable::PropString, number, value, offset)
            }
            Body::LayerName {
                name,
                text,
                layer,
                datatype,
            } => {
                self.modal.reset();
                Raw::Layer(LayerName {
                    name,
                    text,
                    layers: interval(offset, layer)?,
                    types: interval(offset, datatype)?,
                })
            }
            Body::XName { value, number, .. } => {
                self.modal.reset();
                let cost = (std::mem::size_of::<crate::names::Entry>() + value.len()) as u64;
                self.modal.budget.charge(cost, offset)?;
                self.retained.charge(cost, offset)?;
                // §32.3 and §32.4 apply the numbering and conflict rules to XNAME too.
                self.xname.define(offset, value, number)?;
                Raw::XName
            }
            Body::Cell(r) => {
                self.modal.reset();
                Raw::Cell(r)
            }
            Body::XyAbsolute | Body::XyRelative => {
                if !cell_open {
                    return Err(not_in_cell(offset));
                }
                self.modal.set_xy_relative(id == 16);
                Raw::Xy
            }
            Body::XElement { .. } => {
                if !cell_open {
                    return Err(not_in_cell(offset));
                }
                Raw::XElement
            }
            Body::Property(b) => Raw::Property(read_property(offset, Some(b), &mut self.modal)?),
            Body::PropertyRepeat => Raw::Property(read_property(offset, None, &mut self.modal)?),
        };
        if !matches!(
            raw,
            Raw::Element | Raw::Property(_) | Raw::Xy | Raw::XElement
        ) {
            // A name record or a CELL ends the cell before it (§20.3).
            self.cell_open = false;
        }
        Ok((id, offset, raw))
    }

    /// Decodes the element body of the record `read_record` just reported. A record that runs
    /// past the inflate window is decoded again after the window grows. Decoding is repeatable
    /// except for the relative-mode position and the budget, which `rewind` puts back.
    fn decode_element(&mut self, id: u64, offset: u64) -> Result<Element> {
        let mark = self.modal.mark();
        let (element, consumed) = loop {
            let mut cursor = self.reader.element_cursor()?;
            match read_element(id, offset, &mut cursor, &mut self.modal) {
                Ok(element) => break (element, cursor.pos()),
                Err(e @ OasisError::Truncated { .. }) => {
                    if !self.reader.grow()? {
                        return Err(e);
                    }
                    self.modal.rewind(mark);
                }
                Err(e) => return Err(e),
            }
        };
        self.reader.finish_element(consumed)?;
        Ok(element)
    }

    /// Reads the PROPERTY records that follow (and, with `allow_xy`, the XYABSOLUTE and
    /// XYRELATIVE records among them). With `drop` they are read for their modal effect and
    /// discarded.
    fn collect_properties(&mut self, allow_xy: bool, drop: bool) -> Result<Vec<Property>> {
        let mut out = Vec::new();
        loop {
            match self.reader.peek_id()? {
                Some(28 | 29) => {}
                Some(15 | 16) if allow_xy => {}
                _ => return Ok(out),
            }
            let Some(rec) = self.reader.next()? else {
                return Ok(out);
            };
            let (id, offset) = (rec.id, rec.offset);
            let p = match rec.body {
                Body::XyAbsolute | Body::XyRelative => {
                    self.modal.set_xy_relative(id == 16);
                    continue;
                }
                Body::Property(b) => read_property(offset, Some(b), &mut self.modal)?,
                Body::PropertyRepeat => read_property(offset, None, &mut self.modal)?,
                _ => return Ok(out),
            };
            if drop {
                if matches!(p.name, NameRef::Name(_)) {
                    self.discarded_inline_prop.get_or_insert(offset);
                }
            } else {
                self.prop_offsets.push(offset);
                out.push(p);
            }
        }
    }
}

fn retained_budget(opts: &ReadOptions, bytes: &[u8]) -> ModelBudget {
    ModelBudget::new(
        opts.max_model_bytes,
        opts.model_bytes_per_input_byte,
        bytes.len() as u64,
    )
}

/// True when a record with this id (`None` for END) ends the cell before it.
fn ends_cell(id: Option<u64>) -> bool {
    match id {
        None => true,
        Some(i) => matches!(i, 3..=14 | 30 | 31),
    }
}

fn name_entry(table: NameTable, number: Option<u64>, bytes: Vec<u8>, offset: u64) -> Raw {
    Raw::Name(NameEntry {
        table,
        number,
        bytes,
        properties: Vec::new(),
        offset,
    })
}

fn not_in_cell(offset: u64) -> OasisError {
    OasisError::InvalidValue {
        offset,
        what: "record outside a cell",
    }
}

fn bounds(offset: u64, a: u64, b: u64) -> Result<(u64, u64)> {
    if a > b {
        return Err(OasisError::InvalidValue {
            offset,
            what: "interval bounds",
        });
    }
    Ok((a, b))
}

fn interval(offset: u64, i: Interval) -> Result<(u64, u64)> {
    match i {
        Interval::All => Ok((0, u64::MAX)),
        Interval::UpTo(a) => Ok((0, a)),
        Interval::From(a) => Ok((a, u64::MAX)),
        Interval::Exact(a) => Ok((a, a)),
        Interval::Range(a, b) => bounds(offset, a, b),
    }
}

/// Bytes of a gzip-wrapped file that `probe` inflates to find START.
const GZIP_PREFIX: u64 = 64 << 10;

/// What a file declares about itself in START and END.
#[derive(Clone, Debug, PartialEq)]
pub struct FileFeatures {
    /// The input is gzip-wrapped. Random access is then impossible, `strict` is false and
    /// `validation_scheme` is 0 (END is not read), and `table_offsets` is what START holds.
    pub gzip: bool,
    /// The version string START carries (§13.2).
    pub version: String,
    /// Grid steps per micron (§13.3).
    pub unit: f64,
    /// START says the table offsets are in END (§13.4).
    pub offsets_in_end: bool,
    /// The table offsets, from START or END; `None` for a gzip-wrapped file whose offsets are in
    /// END.
    pub table_offsets: Option<TableOffsets>,
    /// The cellname table has a nonzero offset flagged strict and every table with a nonzero
    /// offset is flagged strict (§13.8).
    pub strict: bool,
    /// END's validation scheme (§14.4): 0 none, 1 CRC-32, 2 CHECKSUM32.
    pub validation_scheme: u8,
}

/// Reads START and, for a file that is not gzip-wrapped, the 256 bytes of END at its end. The
/// signature is not checked. A gzip-wrapped input is inflated only as far as its first 64 KiB,
/// so `probe` is cheap on it and a caller can refuse an oversized gzip file after it returns
/// (`features.gzip`).
pub fn probe(bytes: &[u8], opts: &ReadOptions) -> Result<FileFeatures> {
    if bytes.starts_with(&[0x1F, 0x8B]) {
        // Only the magic bytes and START are needed (§6.4, §13); with its table-offsets
        // structure START is under 150 bytes, so a fixed prefix of the inflated data is plenty
        // and a huge or hostile gzip body is never inflated.
        let mut prefix = Vec::new();
        MultiGzDecoder::new(bytes)
            .take(GZIP_PREFIX)
            .read_to_end(&mut prefix)
            .map_err(|_| OasisError::InvalidValue {
                offset: 0,
                what: "gzip data",
            })?;
        let (_, start) = RecordReader::new(&prefix, *opts)?;
        return Ok(FileFeatures {
            gzip: true,
            version: start.version,
            unit: start.unit,
            offsets_in_end: start.offsets_in_end,
            table_offsets: start.table_offsets,
            strict: false,
            validation_scheme: 0,
        });
    }
    let (_, start) = RecordReader::new(bytes, *opts)?;
    let bad = |offset: u64, what| OasisError::InvalidValue { offset, what };
    let at = bytes
        .len()
        .checked_sub(256)
        .filter(|&a| a >= 13)
        .ok_or(bad(bytes.len() as u64, "END record"))?;
    let mut cur = Cursor::new(&bytes[at..], at as u64);
    if cur.uint()? != 2 {
        return Err(bad(at as u64, "END record"));
    }
    let in_end = if start.offsets_in_end {
        Some(read_table_offsets(&mut cur)?)
    } else {
        None
    };
    cur.bstring()?;
    let scheme_at = cur.offset();
    let validation_scheme = match cur.uint()? {
        s @ 0..=2 => s as u8,
        _ => return Err(bad(scheme_at, "validation scheme")),
    };
    let table_offsets = start.table_offsets.or(in_end);
    let strict = table_offsets.is_some_and(|t| is_strict(&t));
    Ok(FileFeatures {
        gzip: false,
        version: start.version,
        unit: start.unit,
        offsets_in_end: start.offsets_in_end,
        table_offsets,
        strict,
        validation_scheme,
    })
}

fn is_strict(t: &TableOffsets) -> bool {
    let all = [
        t.cellname,
        t.textstring,
        t.propname,
        t.propstring,
        t.layername,
        t.xname,
    ];
    t.cellname.0 && t.cellname.1 != 0 && all.iter().all(|&(strict, at)| at == 0 || strict)
}

/// Reads the name tables of a strict-mode file from their regions alone: propname and
/// propstring first, then cellname, textstring and layername, each from its offset. A table
/// extends over records of its own kind (both numbered forms) with the PROPERTY records attached
/// to them, PAD, and the contents of any CBLOCK, and stops at the first record of another kind
/// or at END. An offset that does not lead to such a record is `InvalidValue`; a file that is
/// not strict is `NotStrict`. The XNAME table is not read.
///
/// The tables share one model budget, sized as for a whole-file read of `bytes`.
pub fn read_strict_tables(
    bytes: &[u8],
    features: &FileFeatures,
    opts: &ReadOptions,
) -> Result<NameTables> {
    let t = match features.table_offsets {
        Some(t) if features.strict && !features.gzip => t,
        _ => return Err(OasisError::NotStrict),
    };
    let order = [
        (t.propname.1, 7, 8),
        (t.propstring.1, 9, 10),
        (t.cellname.1, 3, 4),
        (t.textstring.1, 5, 6),
        (t.layername.1, 11, 12),
    ];
    let mut tables = NameTables::new();
    // One budget across the runs.
    let mut used = 0;
    for (at, lo, hi) in order {
        if at == 0 {
            continue;
        }
        let mut stream = OasisStream::table_at(bytes, at, lo, hi, opts)?;
        stream.budget_mut().set_used(used);
        while let Some(item) = stream.next()? {
            let offset = stream.item_offset();
            match item {
                StreamItem::Name(e) => {
                    stream
                        .budget_mut()
                        .charge(NameTables::entry_cost(&e), offset)?;
                    tables.add_with_offsets(&e, stream.property_offsets())?;
                }
                StreamItem::LayerName(l, props) => {
                    stream
                        .budget_mut()
                        .charge(NameTables::layer_cost(&l), offset)?;
                    let at = stream.property_offsets().iter().copied();
                    tables.add_layer(l, at.zip(props).collect());
                }
                _ => {}
            }
        }
        used = stream.budget_mut().used();
    }
    Ok(tables)
}
