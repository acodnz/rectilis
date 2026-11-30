// SPDX-License-Identifier: MIT OR Apache-2.0
//! An element-level strict OASIS writer: cells are written one element at a time, so memory is
//! one element plus one CBLOCK, never a whole cell or library.
//!
//! The file is strict (§13.8) by construction. START carries offset-flag 1, so the table
//! offsets sit in END (§13.4, §14) and START does not depend on anything written later. Cells
//! come first, each CELL record outside any CBLOCK (§35.4) with its body in CBLOCKs, then the
//! five tables in the order cellname, textstring, propname, propstring, layername (§13.9), each
//! flagged strict in END with the offset of its first record, or of the CBLOCK that holds it.
//!
//! Names are numbered on first sight, in the order the writer meets them, so a cell, text
//! string, property name or property string costs one hash lookup per use and a table entry once.
//! The cellname table carries `S_CELL_OFFSET` (§15.3, A2-2.3) first among each entry's
//! properties: the offset of the CELL record, or 0 for a name that was referenced but never
//! written. The table entries stay in memory until [`OasisStreamWriter::finish`]; they are the
//! only thing that grows with the number of distinct names rather than with one element.
//!
//! With `cblocks`, the records of a cell body or a table are grouped into CBLOCKs (§35). The open
//! group is closed, and a new one opened, between elements (an element and the PROPERTY records
//! after it stay together) as soon as adding the next element would take it over
//! [`StreamWriteOptions::cblock_raw_limit`], or it reaches the limit. A single element larger
//! than the limit gets a CBLOCK of its own. Modal variables (§10) carry across CBLOCK boundaries,
//! which §35 allows because a CBLOCK is only a compressed run of ordinary records.
//!
//! END is validated over the whole stream by hashing every byte as it is written, from the START
//! record id on (§14.4). Output is a pure function of the calls made.
//!
//! After any error from a method the writer is poisoned: every later call, `finish` included,
//! fails. A rejected element may already have changed the modal variables (§10) and the name
//! tables, so carrying on would write valid-looking records that mean something else.

use std::io::{self, Write};

use crate::library::LayerName;
use crate::model::{Element, NameRef, Property};
use crate::property::PropValue;
use crate::writer::{
    CELL, Emitter, MAGIC, NameNumbers, Offsets, PROPNAME, PROPSTRING, TEXT, Tables, Validation,
    bad, check_a, check_n, end_unsigned, is_cell_offset, put_astring, put_bytes, put_cblock,
    put_interval, put_layer_name, put_nstring, put_real, put_uint,
};

/// What [`OasisStreamWriter`] writes; see the module documentation.
#[derive(Clone, Copy, Debug)]
pub struct StreamWriteOptions {
    /// Group cell bodies and tables into CBLOCKs (§35).
    pub cblocks: bool,
    /// The most raw bytes a CBLOCK holds, apart from a single element larger than that.
    pub cblock_raw_limit: u64,
    /// The validation scheme written in END (§14.4).
    pub validation: Validation,
    /// Omit any field equal to its modal variable (§10).
    pub use_modal: bool,
}

impl Default for StreamWriteOptions {
    fn default() -> Self {
        Self {
            cblocks: true,
            cblock_raw_limit: 1 << 20,
            validation: Validation::Crc32,
            use_modal: true,
        }
    }
}

/// Counts and hashes everything written after the magic bytes.
struct Sink<W> {
    inner: W,
    pos: u64,
    validation: Validation,
    crc: crc32fast::Hasher,
    sum: u32,
    hashing: bool,
}

impl<W: Write> Sink<W> {
    fn put(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.inner.write_all(bytes)?;
        self.pos += bytes.len() as u64;
        if self.hashing {
            match self.validation {
                Validation::None => {}
                Validation::Crc32 => self.crc.update(bytes),
                Validation::Checksum32 => {
                    self.sum = bytes
                        .iter()
                        .fold(self.sum, |s, &b| s.wrapping_add(u32::from(b)));
                }
            }
        }
        Ok(())
    }
}

/// Numbers names on first sight, checking that the format can carry them (§7.4).
#[derive(Default)]
struct Interner {
    tables: Tables,
}

impl NameNumbers for Interner {
    fn number(&mut self, table: usize, name: &[u8]) -> io::Result<u64> {
        if !self.tables.t[table].index.contains_key(name) {
            match (table, std::str::from_utf8(name)) {
                (PROPSTRING, _) => {}
                (_, Err(_)) => return Err(bad("name is not text")),
                (TEXT, Ok(s)) => check_a(s)?,
                (_, Ok(s)) => check_n(s)?,
            }
        }
        Ok(self.tables.t[table].intern(name) as u64)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// Before the first cell: file properties may still be written.
    Header,
    InCell,
    BetweenCells,
}

/// The writer; see the module documentation.
pub struct OasisStreamWriter<W: Write> {
    sink: Sink<W>,
    opts: StreamWriteOptions,
    e: Emitter<Interner>,
    /// The open group of records.
    buf: Vec<u8>,
    /// The record (or element with its properties) being built.
    rec: Vec<u8>,
    packed: Vec<u8>,
    layer_names: Vec<LayerName>,
    /// Offset of each written cell's CELL record, by cellname number.
    cell_at: Vec<Option<u64>>,
    phase: Phase,
    poisoned: bool,
}

impl<W: Write> OasisStreamWriter<W> {
    /// Writes the magic bytes (§6.4) and START (§13) with offset-flag 1. Only version `"1.0"`
    /// can be written.
    pub fn new(mut out: W, version: &str, unit: f64, opts: StreamWriteOptions) -> io::Result<Self> {
        if version != "1.0" {
            return Err(bad("only OASIS version 1.0 can be written"));
        }
        if !unit.is_finite() || unit <= 0.0 {
            return Err(bad("unit must be finite and positive"));
        }
        let mut start = vec![1];
        put_astring(&mut start, version)?;
        put_real(&mut start, unit);
        put_uint(&mut start, 1);
        out.write_all(MAGIC)?;
        let mut sink = Sink {
            inner: out,
            pos: MAGIC.len() as u64,
            validation: opts.validation,
            crc: crc32fast::Hasher::new(),
            sum: 0,
            hashing: true,
        };
        sink.put(&start)?;
        Ok(Self {
            sink,
            opts,
            e: Emitter::new(opts.use_modal, true, Interner::default()),
            buf: Vec::new(),
            rec: Vec::new(),
            packed: Vec::new(),
            layer_names: Vec::new(),
            cell_at: Vec::new(),
            phase: Phase::Header,
            poisoned: false,
        })
    }

    /// Runs `f` unless the writer is poisoned, and poisons it if `f` fails.
    fn guard<T>(&mut self, f: impl FnOnce(&mut Self) -> io::Result<T>) -> io::Result<T> {
        if self.poisoned {
            return Err(bad("writer is unusable after an earlier error"));
        }
        let r = f(self);
        if r.is_err() {
            self.poisoned = true;
        }
        r
    }

    /// A property of the file itself, directly after START (§31.8). Only before the first cell.
    pub fn file_property(&mut self, p: &Property) -> io::Result<()> {
        self.guard(|w| w.file_property_inner(p))
    }

    fn file_property_inner(&mut self, p: &Property) -> io::Result<()> {
        if self.phase != Phase::Header {
            return Err(bad("file properties come before the first cell"));
        }
        self.rec.clear();
        self.e.property(&mut self.rec, p)?;
        self.sink.put(&self.rec)
    }

    /// A LAYERNAME (§19), kept for the table at the end.
    pub fn layer_name(&mut self, l: &LayerName) -> io::Result<()> {
        self.guard(|w| w.layer_name_inner(l))
    }

    fn layer_name_inner(&mut self, l: &LayerName) -> io::Result<()> {
        check_n(&l.name)?;
        let mut scratch = Vec::new();
        put_interval(&mut scratch, l.layers)?;
        put_interval(&mut scratch, l.types)?;
        self.layer_names.push(l.clone());
        Ok(())
    }

    /// Starts a cell: writes its CELL record (§20) and the properties after it, and returns the
    /// record's file offset. A name begun twice, or a cell begun inside a cell, is
    /// `InvalidInput`.
    pub fn begin_cell(&mut self, name: &str, properties: &[Property]) -> io::Result<u64> {
        self.guard(|w| w.begin_cell_inner(name, properties))
    }

    fn begin_cell_inner(&mut self, name: &str, properties: &[Property]) -> io::Result<u64> {
        if self.phase == Phase::InCell {
            return Err(bad("a cell is already open"));
        }
        check_n(name)?;
        let number = self.e.names_mut().number(CELL, name.as_bytes())?;
        if self
            .cell_at
            .get(number as usize)
            .copied()
            .flatten()
            .is_some()
        {
            return Err(bad(format!("cell {name:?} is written twice")));
        }
        self.e.modal = Default::default();
        self.rec.clear();
        for p in properties {
            self.e.property(&mut self.rec, p)?;
        }
        let offset = self.sink.pos;
        let mut cell = vec![13];
        put_uint(&mut cell, number);
        self.sink.put(&cell)?;
        if self.cell_at.len() <= number as usize {
            self.cell_at.resize(number as usize + 1, None);
        }
        self.cell_at[number as usize] = Some(offset);
        self.phase = Phase::InCell;
        self.push_record()?;
        Ok(offset)
    }

    /// A property of the open cell, written directly after those already given (§31.8). This is
    /// how a cell's properties stream when they are not all known at `begin_cell`.
    pub fn cell_property(&mut self, p: &Property) -> io::Result<()> {
        self.guard(|w| w.cell_property_inner(p))
    }

    fn cell_property_inner(&mut self, p: &Property) -> io::Result<()> {
        if self.phase != Phase::InCell {
            return Err(bad("no cell is open"));
        }
        self.rec.clear();
        self.e.property(&mut self.rec, p)?;
        self.push_record()
    }

    /// An element of the open cell with its properties (§22 to §34, §31.8).
    pub fn element(&mut self, el: &Element) -> io::Result<()> {
        self.guard(|w| w.element_inner(el))
    }

    fn element_inner(&mut self, el: &Element) -> io::Result<()> {
        if self.phase != Phase::InCell {
            return Err(bad("no cell is open"));
        }
        self.rec.clear();
        self.e.element(&mut self.rec, el)?;
        for p in el.properties() {
            self.e.property(&mut self.rec, p)?;
        }
        self.push_record()
    }

    /// Closes the open cell, writing out its last CBLOCK.
    pub fn end_cell(&mut self) -> io::Result<()> {
        self.guard(|w| w.end_cell_inner())
    }

    fn end_cell_inner(&mut self) -> io::Result<()> {
        if self.phase != Phase::InCell {
            return Err(bad("no cell is open"));
        }
        self.flush_block()?;
        self.phase = Phase::BetweenCells;
        Ok(())
    }

    /// Sets the properties that follow `name`'s CELLNAME record in the table (§15.3, §31.8),
    /// replacing any set before. An `S_CELL_OFFSET` among them is dropped and regenerated. It may
    /// be called at any time before `finish`, including between `begin_cell` and `end_cell`, and
    /// for a name that is only referenced.
    pub fn cell_name_properties(&mut self, name: &str, props: &[Property]) -> io::Result<()> {
        self.guard(|w| w.cell_name_properties_inner(name, props))
    }

    fn cell_name_properties_inner(&mut self, name: &str, props: &[Property]) -> io::Result<()> {
        check_n(name)?;
        let number = self.e.names_mut().number(CELL, name.as_bytes())? as usize;
        self.e.names_mut().tables.t[CELL].props[number] = props
            .iter()
            .filter(|p| !is_cell_offset(p))
            .cloned()
            .collect();
        Ok(())
    }

    /// `begin_cell`, every element and `end_cell`. The cell's `name_properties` are given to
    /// [`cell_name_properties`](Self::cell_name_properties).
    pub fn write_cell(&mut self, cell: &crate::library::Cell) -> io::Result<u64> {
        self.guard(|w| w.write_cell_inner(cell))
    }

    fn write_cell_inner(&mut self, cell: &crate::library::Cell) -> io::Result<u64> {
        let offset = self.begin_cell_inner(&cell.name, &cell.properties)?;
        self.cell_name_properties_inner(&cell.name, &cell.name_properties)?;
        for el in &cell.elements {
            self.element_inner(el)?;
        }
        self.end_cell_inner()?;
        Ok(offset)
    }

    /// Writes the tables and END and returns the sink. A cell left open is `InvalidInput`.
    pub fn finish(self) -> io::Result<W> {
        if self.poisoned {
            return Err(bad("writer is unusable after an earlier error"));
        }
        self.finish_inner()
    }

    fn finish_inner(mut self) -> io::Result<W> {
        if self.phase == Phase::InCell {
            return Err(bad("a cell is still open"));
        }
        if !self.e.names().tables.t[CELL].names.is_empty() {
            self.e.names_mut().number(PROPNAME, b"S_CELL_OFFSET")?;
        }
        let mut offsets: Offsets = [(true, 0); 6];
        // Implicit-number record ids of CELLNAME, TEXTSTRING, PROPNAME, PROPSTRING.
        let ids = [3u8, 5, 7, 9];
        for k in [CELL, TEXT, PROPNAME, PROPSTRING] {
            if self.e.names().tables.t[k].names.is_empty() {
                continue;
            }
            offsets[k].1 = self.sink.pos;
            // An entry's properties can add names to a table not yet written, and only that.
            let mut i = 0;
            while i < self.e.names().tables.t[k].names.len() {
                self.e.modal = Default::default();
                self.rec.clear();
                self.rec.push(ids[k]);
                let name = self.e.names().tables.t[k].names[i].clone();
                match k {
                    TEXT => put_astring(&mut self.rec, &String::from_utf8_lossy(&name))?,
                    PROPSTRING => put_bytes(&mut self.rec, &name),
                    _ => put_nstring(&mut self.rec, &String::from_utf8_lossy(&name))?,
                }
                let mut props = std::mem::take(&mut self.e.names_mut().tables.t[k].props[i]);
                if k == CELL {
                    let at = self.cell_at.get(i).copied().flatten().unwrap_or(0);
                    props.insert(
                        0,
                        Property {
                            name: NameRef::Name("S_CELL_OFFSET".to_string()),
                            values: vec![PropValue::UInt(at)],
                            standard: true,
                        },
                    );
                }
                for p in &props {
                    self.e.property(&mut self.rec, p)?;
                }
                self.push_record()?;
                i += 1;
            }
            self.flush_block()?;
        }
        if !self.layer_names.is_empty() {
            offsets[4].1 = self.sink.pos;
            for l in std::mem::take(&mut self.layer_names) {
                self.rec.clear();
                put_layer_name(&mut self.rec, &l)?;
                self.push_record()?;
            }
            self.flush_block()?;
        }
        let end = end_unsigned(true, &offsets, self.opts.validation)?;
        self.sink.put(&end)?;
        let signature = match self.opts.validation {
            Validation::None => None,
            Validation::Crc32 => Some(self.sink.crc.clone().finalize()),
            Validation::Checksum32 => Some(self.sink.sum),
        };
        if let Some(s) = signature {
            self.sink.hashing = false;
            self.sink.put(&s.to_le_bytes())?;
        }
        self.sink.inner.flush()?;
        Ok(self.sink.inner)
    }

    /// Moves `rec` into the open group, closing the group first if `rec` would not fit.
    fn push_record(&mut self) -> io::Result<()> {
        let limit = usize::try_from(self.opts.cblock_raw_limit).unwrap_or(usize::MAX);
        if !self.buf.is_empty() && self.buf.len() + self.rec.len() > limit {
            self.flush_block()?;
        }
        self.buf.extend_from_slice(&self.rec);
        if self.buf.len() >= limit {
            self.flush_block()?;
        }
        Ok(())
    }

    /// Writes the open group, as a CBLOCK (§35) or as it is.
    fn flush_block(&mut self) -> io::Result<()> {
        if self.buf.is_empty() {
            return Ok(());
        }
        if self.opts.cblocks {
            self.packed.clear();
            put_cblock(&mut self.packed, &self.buf)?;
            self.sink.put(&self.packed)?;
        } else {
            self.sink.put(&self.buf)?;
        }
        self.buf.clear();
        Ok(())
    }
}
