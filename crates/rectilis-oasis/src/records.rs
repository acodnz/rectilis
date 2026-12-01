// SPDX-License-Identifier: MIT OR Apache-2.0
//! Record-level reading of an OASIS file: magic bytes, START, END and its validation, CBLOCK
//! decompression, and the bodies of every record whose length does not depend on modal state.
//!
//! OASIS records carry no length prefix (§11.3), so a record cannot be skipped without being
//! decoded. [`RecordReader::next`] therefore decodes the full body of every record that can be
//! decoded without modal variables (the START, name, CELL, XY-mode, PROPERTY, XNAME and XELEMENT
//! records of §13 to §21 and §31 to §33). The element records, ids 17 to 27 and 33, depend on
//! the modal variables of §22 to §34, so they are handed back as [`Body::Element`] with a cursor
//! positioned on the body. The caller decodes the body from that cursor and then reports how
//! many bytes it used with [`RecordReader::finish_element`]; only then can `next` continue.
//! That keeps the modal-variable code out of this file and lets it read straight from the
//! reader's buffer without copying, including inside a CBLOCK.
//!
//! A CBLOCK is inflated through a window rather than whole. The window starts at the smaller of
//! the declared size and 1 MiB and doubles only when a single record does not fit, up to
//! [`ReadOptions::max_record_bytes`]; consumed bytes are dropped from its front each time it is
//! refilled. A body decoder that runs out of window reports `Truncated`; the caller (or `next`,
//! for the records it decodes itself) then calls [`RecordReader::grow`] and decodes again.

use std::borrow::Cow;
use std::io::Read;

use flate2::bufread::GzDecoder;
use flate2::{Decompress, FlushDecompress, Status};

use crate::cursor::Cursor;
use crate::error::{OasisError, Result};
use crate::property::{PropValue, read_prop_value};

/// The 13 magic bytes (§6.4).
const MAGIC: &[u8; 13] = b"%SEMI-OASIS\r\n";
/// Total length of the END record, record id included (§14.2).
const END_LEN: usize = 256;
/// The largest inflate ratio of RFC 1951 (about 1032 to 1), plus slack for tiny blocks.
const MAX_RATIO: u64 = 1032;
const RATIO_SLACK: u64 = 64;
/// Starting size of the inflate window of a CBLOCK, at most.
const INITIAL_WINDOW: u64 = 1 << 20;
/// How far the file may be read ahead of the running signature (§14.4) before it is brought up
/// to date.
const SIGN_STEP: usize = 64 << 10;

/// Limits and switches for reading.
#[derive(Clone, Copy, Debug)]
pub struct ReadOptions {
    /// Hard ceiling on the total bytes the file may inflate to, counting a gzip wrapper and
    /// every CBLOCK. The cap actually applied is the smaller of this and `inflate_base +
    /// max_inflation_ratio * n`, where `n` is the length of the byte slice handed to the parser
    /// before any inflation. A CBLOCK whose declared size does not fit the remaining cap is
    /// rejected before it is inflated, and a gzip wrapper stops inflating at the cap (the error
    /// is `CblockTooLarge` or `GzipTooLarge`). Without the ratio a few hundred bytes of gzip
    /// could expand into gigabytes of records, each of which grows the model.
    pub max_inflated_bytes: u64,
    /// Fixed part of the inflation cap; see `max_inflated_bytes`.
    pub inflate_base: u64,
    /// Inflation allowed per raw input byte; see `max_inflated_bytes`. Real CBLOCK files inflate
    /// about 3 to 1.
    pub max_inflation_ratio: u64,
    /// Check the END validation signature (§14).
    pub verify_validation: bool,
    /// Fixed part of the budget for the memory the parsed model may take. Everything the parser
    /// creates is charged at its in-memory size, the stored value plus its owned heap data: each
    /// element, property, name-table entry, cell and layer name, every point list, repetition
    /// offset list and string, and each copy made of a reused modal value or of a name resolved
    /// from a table. Data is charged whether it is fresh or reused; a record's own bytes are read
    /// into temporary buffers first, which the input length bounds.
    ///
    /// The budget for one `parse_oasis` call is `max_model_bytes + model_bytes_per_input_byte *
    /// n`, where `n` is the length of the byte slice handed to the parser, before any gzip or
    /// CBLOCK inflation, taken once up front. The charged model is therefore at most that.
    /// The real peak is about twice that, since `finish` holds the raw and the resolved elements
    /// together and vector growth slack is not charged, plus a constant overhead (the modal
    /// variables, the name-table indexes and the largest single record), however much the input
    /// inflates to. Going over is `OasisError::ModelTooLarge`,
    /// at the record that did it.
    pub max_model_bytes: u64,
    /// See `max_model_bytes`.
    pub model_bytes_per_input_byte: u64,
    /// The most bytes one record may span inside a CBLOCK. A CBLOCK is inflated through a
    /// window that never grows past this, so it also bounds the memory a CBLOCK takes however
    /// large it declares itself (the declared size is still checked against the inflation cap
    /// first). A record that needs more is `RecordTooLarge`. Records outside a CBLOCK are not
    /// limited by it.
    pub max_record_bytes: u64,
}

impl Default for ReadOptions {
    fn default() -> Self {
        Self {
            max_inflated_bytes: 8 << 30,
            inflate_base: 8 << 20,
            max_inflation_ratio: 256,
            verify_validation: true,
            max_model_bytes: 64 << 20,
            model_bytes_per_input_byte: 128,
            max_record_bytes: 256 << 20,
        }
    }
}

/// The table-offsets structure (§13.5): for each table a strict-mode flag and a byte offset.
/// An offset of 0 means the table is absent (§13.6).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TableOffsets {
    /// Whether the CELLNAME table is strict, and where it starts.
    pub cellname: (bool, u64),
    /// Whether the TEXTSTRING table is strict, and where it starts.
    pub textstring: (bool, u64),
    /// Whether the PROPNAME table is strict, and where it starts.
    pub propname: (bool, u64),
    /// Whether the PROPSTRING table is strict, and where it starts.
    pub propstring: (bool, u64),
    /// Whether the LAYERNAME table is strict, and where it starts.
    pub layername: (bool, u64),
    /// Whether the XNAME table is strict, and where it starts.
    pub xname: (bool, u64),
}

/// What START says (§13).
#[derive(Clone, Debug, PartialEq)]
pub struct StartInfo {
    /// The version string the record carries (§13.2).
    pub version: String,
    /// Grid steps per micron (§13.3).
    pub unit: f64,
    /// The table offsets stored in START. `None` when they are stored in END instead, in which
    /// case they are available from [`RecordReader::table_offsets`] once END has been read.
    pub table_offsets: Option<TableOffsets>,
    /// True when offset-flag is 1: the table offsets are in END (§13.4).
    pub offsets_in_end: bool,
    /// True when the input was a gzip wrapper. Offsets in the table-offsets structure and in
    /// errors then refer to the inflated bytes, and random access to the file is lost.
    pub was_gzipped: bool,
}

/// A LAYERNAME interval (§19.4, Table 19-1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] // public only for integration tests
pub enum Interval {
    /// Type 0: every number.
    All,
    /// Type 1: 0 up to and including the bound.
    UpTo(u64),
    /// Type 2: the bound upwards.
    From(u64),
    /// Type 3: exactly the bound.
    Exact(u64),
    /// Type 4: from the first bound to the second.
    Range(u64, u64),
}

/// The target of a CELL record (§20).
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] // public only for integration tests
pub enum CellRef {
    /// Record 13: a CELLNAME reference number.
    Number(u64),
    /// Record 14: the name stored in place.
    Name(String),
}

/// The property name field of a PROPERTY record (§31.4).
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] // public only for integration tests
pub enum PropNameField {
    /// A PROPNAME reference number.
    Ref(u64),
    /// The name stored in place.
    Name(String),
}

/// A PROPERTY record, record 28 (§31).
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)] // public only for integration tests
pub struct PropertyBody {
    /// The S bit: a standard property.
    pub standard: bool,
    /// `None` when C is 0 and the previous property name applies.
    pub name: Option<PropNameField>,
    /// `None` when V is 1 and the previous value list applies.
    pub values: Option<Vec<PropValue>>,
}

/// A decoded record body.
#[derive(Debug)]
#[doc(hidden)] // public only for integration tests
pub enum Body<'a> {
    /// Records 3 and 4 (§15). `number` is `Some` only for record 4.
    CellName { name: String, number: Option<u64> },
    /// Records 5 and 6 (§16).
    TextString { text: String, number: Option<u64> },
    /// Records 7 and 8 (§17).
    PropName { name: String, number: Option<u64> },
    /// Records 9 and 10 (§18). The string is kept as raw bytes because its type depends on the
    /// property that refers to it.
    PropString { value: Vec<u8>, number: Option<u64> },
    /// Records 11 and 12 (§19). `text` is true for record 12.
    LayerName {
        name: String,
        text: bool,
        layer: Interval,
        datatype: Interval,
    },
    /// Records 13 and 14 (§20).
    Cell(CellRef),
    /// Record 15 (§21).
    XyAbsolute,
    /// Record 16 (§21).
    XyRelative,
    /// Record 28 (§31).
    Property(PropertyBody),
    /// Record 29 (§31.2): repeat the previous property.
    PropertyRepeat,
    /// Records 30 and 31 (§32). `number` is `Some` only for record 31.
    XName {
        attribute: u64,
        value: Vec<u8>,
        number: Option<u64>,
    },
    /// Record 32 (§33).
    XElement { attribute: u64, data: Vec<u8> },
    /// An element record (ids 17 to 27 and 33). The cursor sits on the first byte after the
    /// record id and runs to the end of the buffer. Decode the body, then pass the cursor's
    /// [`Cursor::pos`] to [`RecordReader::finish_element`].
    Element { cursor: Cursor<'a> },
}

/// One record: its id, the file offset it starts at, and its body. Records read from inside a
/// CBLOCK report the offset of the CBLOCK.
#[derive(Debug)]
#[doc(hidden)] // public only for integration tests
pub struct Record<'a> {
    pub id: u64,
    pub offset: u64,
    pub body: Body<'a>,
}

/// The CBLOCK being read: its inflate window and the state of the inflater behind it.
struct Inner {
    /// Inflated bytes not yet dropped; `pos` is the next unread one.
    buf: Vec<u8>,
    pos: usize,
    /// Most bytes `buf` may hold now; doubles up to the reader's `max_window`.
    cap: usize,
    /// File offset of the CBLOCK record.
    offset: u64,
    dec: Decompress,
    /// Compressed bytes not yet fed to `dec`, as a range of the reader's `data`.
    comp_pos: usize,
    comp_end: usize,
    declared: u64,
    /// Bytes inflated so far, including those already dropped from the window.
    produced: u64,
    /// The deflate stream has ended and its length matched the declared one.
    finished: bool,
}

/// Reads an OASIS file record by record. Public only so the integration tests and the layers
/// above can reach it; not a stable interface.
#[doc(hidden)]
pub struct RecordReader<'a> {
    data: Cow<'a, [u8]>,
    pos: usize,
    inner: Option<Inner>,
    verify: bool,
    /// False for a reader made by `at`, which has not seen START and so cannot judge END.
    check_end: bool,
    budget: u64,
    /// The most values one PROPERTY record may carry: the whole model budget over the size of a
    /// value, so that a count cannot drive an allocation the budget would refuse afterwards.
    max_property_values: u64,
    max_window: usize,
    peak_window: usize,
    offsets_in_end: bool,
    table_offsets: Option<TableOffsets>,
    done: bool,
    /// File offset of the END record once it has been read.
    end_start: u64,
    awaiting_element: bool,
    /// A CBLOCK record (§35) has been opened.
    cblock_seen: bool,
    /// The validation signature (§14.4) of the bytes from START up to `signed`, kept up as the
    /// file is read, so that END does not read the whole file again: a reader over a mapped file
    /// whose consumed pages are released would otherwise fault every page back in at END.
    signature: Signature,
    signed: usize,
}

/// Both validation signatures (§14.4) of a run of bytes, since START does not say which scheme
/// END will name.
#[derive(Clone, Default)]
struct Signature {
    crc: crc32fast::Hasher,
    sum: u32,
}

impl Signature {
    fn update(&mut self, bytes: &[u8]) {
        self.crc.update(bytes);
        self.sum = bytes
            .iter()
            .fold(self.sum, |sum, &b| sum.wrapping_add(u32::from(b)));
    }

    /// The scheme's signature (1 CRC-32, 2 checksum-32) of these bytes, and of the magic bytes
    /// followed by them.
    fn finish(&self, scheme: u64) -> (u32, u32) {
        let mut from_magic = Signature::default();
        from_magic.update(MAGIC);
        from_magic.crc.combine(&self.crc);
        if scheme == 1 {
            (self.crc.clone().finalize(), from_magic.crc.finalize())
        } else {
            (self.sum, from_magic.sum.wrapping_add(self.sum))
        }
    }
}

impl<'a> RecordReader<'a> {
    /// Checks the magic bytes (§6.4), reads START (§13) and returns the reader positioned after
    /// it. A gzip wrapper (`1F 8B`) is inflated first, within the inflation cap (see `ReadOptions::max_inflated_bytes`).
    pub fn new(bytes: &'a [u8], opts: ReadOptions) -> Result<(Self, StartInfo)> {
        let cap = inflation_cap(bytes, &opts);
        let (data, was_gzipped) = if bytes.starts_with(&[0x1F, 0x8B]) {
            (Cow::Owned(inflate_gzip(bytes, cap)?), true)
        } else {
            (Cow::Borrowed(bytes), false)
        };
        if data.len() < MAGIC.len() || data[..MAGIC.len()] != MAGIC[..] {
            return Err(OasisError::BadMagic);
        }
        let start_at = MAGIC.len();
        let mut cur = Cursor::new(&data[start_at..], start_at as u64);
        let id = cur.uint()?;
        if id != 1 {
            return Err(OasisError::InvalidValue {
                offset: start_at as u64,
                what: if id == 0 {
                    "PAD before START"
                } else {
                    "first record is not START"
                },
            });
        }
        let (version, unit, offsets_in_end, table_offsets) = read_start_body(&mut cur)?;
        let pos = start_at + cur.pos();
        let budget = cap.saturating_sub(if was_gzipped { data.len() as u64 } else { 0 });
        let info = StartInfo {
            version,
            unit,
            table_offsets,
            offsets_in_end,
            was_gzipped,
        };
        let mut reader = Self::positioned(data, pos, &opts, budget, bytes.len());
        reader.offsets_in_end = offsets_in_end;
        reader.table_offsets = table_offsets;
        Ok((reader, info))
    }

    /// A reader positioned at the record that starts at `offset` of a file that is not
    /// gzip-wrapped, without magic bytes or START: the way to read one cell of a strict-mode file
    /// from its `S_CELL_OFFSET` (§15.3). END is read but not validated, since START has not been
    /// seen. An `offset` before the end of START's magic bytes, at or past the end of `bytes`, or
    /// at something that is not a record id is `InvalidValue`. The reader cannot tell whether
    /// `offset` falls inside a CBLOCK; bytes there decode as garbage and usually fail at the
    /// first record.
    pub fn at(bytes: &'a [u8], offset: u64, opts: ReadOptions) -> Result<Self> {
        let bad = |what| OasisError::InvalidValue { offset, what };
        if bytes.starts_with(&[0x1F, 0x8B]) {
            return Err(bad("random access into a gzip-wrapped file"));
        }
        if offset < MAGIC.len() as u64 || offset >= bytes.len() as u64 {
            return Err(bad("record offset"));
        }
        let pos = offset as usize;
        let id = Cursor::new(&bytes[pos..], offset).uint()?;
        if id > 34 {
            return Err(bad("record offset"));
        }
        let budget = inflation_cap(bytes, &opts);
        let mut reader = Self::positioned(Cow::Borrowed(bytes), pos, &opts, budget, bytes.len());
        reader.check_end = false;
        Ok(reader)
    }

    /// `raw_len` is the length of the input as given (the compressed length for gzip), the one
    /// the model budget is made from.
    fn positioned(
        data: Cow<'a, [u8]>,
        pos: usize,
        opts: &ReadOptions,
        budget: u64,
        raw_len: usize,
    ) -> Self {
        Self {
            data,
            pos,
            inner: None,
            verify: opts.verify_validation,
            check_end: true,
            budget,
            max_property_values: opts.max_model_bytes.saturating_add(
                opts.model_bytes_per_input_byte
                    .saturating_mul(raw_len as u64),
            ) / std::mem::size_of::<PropValue>() as u64,
            max_window: usize::try_from(opts.max_record_bytes).unwrap_or(usize::MAX),
            peak_window: 0,
            offsets_in_end: false,
            table_offsets: None,
            done: false,
            end_start: 0,
            awaiting_element: false,
            cblock_seen: false,
            signature: Signature::default(),
            signed: MAGIC.len(),
        }
    }

    /// Brings the running signature up to the read position once it is [`SIGN_STEP`] behind,
    /// or all the way when `upto` is given.
    fn sign(&mut self, upto: Option<usize>) {
        if !(self.verify && self.check_end) {
            return;
        }
        let end = upto.unwrap_or(self.pos);
        if end > self.signed && (upto.is_some() || end - self.signed >= SIGN_STEP) {
            self.signature.update(&self.data[self.signed..end]);
            self.signed = end;
        }
    }

    /// The table offsets from START, or from END once it has been read when START says they are
    /// there. `None` while END is still ahead.
    pub fn table_offsets(&self) -> Option<&TableOffsets> {
        self.table_offsets.as_ref()
    }

    /// File offset of the next unread byte: the start of the record that `peek_id` or `next`
    /// would see, or the offset of the open CBLOCK while one is being read (data inside a CBLOCK
    /// has no file offset of its own).
    pub fn position(&self) -> u64 {
        self.cursor().offset()
    }

    /// True once a CBLOCK record (§35) has been opened, whether or not it inflated cleanly.
    pub fn cblock_seen(&self) -> bool {
        self.cblock_seen
    }

    /// File offset of the END record, once it has been read; 0 before that.
    pub fn end_offset(&self) -> u64 {
        self.end_start
    }

    /// The next record, or `None` after END has been read and checked. PAD records are skipped
    /// and CBLOCKs are inflated transparently. After an element record, call
    /// [`finish_element`](Self::finish_element) before calling this again.
    // Not an `Iterator`: each record borrows the reader.
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> Result<Option<Record<'_>>> {
        self.check_ready()?;
        let Some((id, id_len, offset)) = self.ahead()? else {
            return Ok(None);
        };
        let body = match id {
            17..=27 | 33 => {
                self.advance(id_len);
                self.awaiting_element = true;
                None
            }
            _ => {
                let (body, consumed) = self.with_window(|r| {
                    let mut cur = r.cursor();
                    cur.uint()?;
                    let body = read_body(&mut cur, id, r.max_property_values)?;
                    Ok((body, cur.pos()))
                })?;
                self.advance(consumed);
                Some(body)
            }
        };
        let body = match body {
            Some(body) => body,
            None => Body::Element {
                cursor: self.cursor(),
            },
        };
        Ok(Some(Record { id, offset, body }))
    }

    /// The id of the next record, without consuming it: PAD records are skipped and a CBLOCK that
    /// starts here is entered. `None` only after END (which is read and checked here, as `next`
    /// would).
    pub fn peek_id(&mut self) -> Result<Option<u64>> {
        self.check_ready()?;
        Ok(self.ahead()?.map(|(id, _, _)| id))
    }

    fn check_ready(&self) -> Result<()> {
        if self.awaiting_element {
            return Err(OasisError::InvalidValue {
                offset: self.cursor().offset(),
                what: "element body not consumed",
            });
        }
        Ok(())
    }

    /// Resumes after an element record. `consumed` must be the [`Cursor::pos`] of the exact
    /// cursor handed out in [`Body::Element`] or by [`element_cursor`](Self::element_cursor),
    /// taken after the body has been decoded; a position from any other cursor would resume at
    /// the wrong byte. Every element body starts with an info byte, so 0 is an error.
    pub fn finish_element(&mut self, consumed: usize) -> Result<()> {
        if !self.awaiting_element {
            return Err(OasisError::InvalidValue {
                offset: self.cursor().offset(),
                what: "no element body pending",
            });
        }
        if consumed == 0 {
            return Err(OasisError::InvalidValue {
                offset: self.cursor().offset(),
                what: "element body consumed no bytes",
            });
        }
        let mut probe = self.cursor();
        probe.bytes(consumed as u64)?;
        self.advance(consumed);
        self.awaiting_element = false;
        Ok(())
    }

    /// A fresh cursor on the body of the element record just returned by `next`, for decoding
    /// again after [`grow`](Self::grow) made it longer. The cursor handed out before `grow` is
    /// stale: `grow` drops consumed bytes from the front of the window.
    pub fn element_cursor(&self) -> Result<Cursor<'_>> {
        if !self.awaiting_element {
            return Err(OasisError::InvalidValue {
                offset: self.cursor().offset(),
                what: "no element body pending",
            });
        }
        Ok(self.cursor())
    }

    /// Inflates more of the open CBLOCK into the window, dropping the bytes already consumed
    /// from its front first. Returns `Ok(false)` when there is nothing more to inflate: no CBLOCK
    /// is open, or it is fully inflated. When the record at the front of the window already
    /// fills it, the window doubles, up to `ReadOptions::max_record_bytes`; a record that needs
    /// more is `RecordTooLarge`.
    ///
    /// Call this when a body decoder returns `Truncated` and decode again from a fresh cursor if
    /// it returns `true`. The decoder may have changed modal state before it failed, so the
    /// caller puts back whatever a second decode would not repeat (for `parse_oasis`, the
    /// relative-mode positions and the copy budget; see `ModalMark`). Errors in the inflated data
    /// itself (§35.5) surface from here, after the records before them have been returned.
    pub fn grow(&mut self) -> Result<bool> {
        let Some(inner) = &mut self.inner else {
            return Ok(false);
        };
        if inner.finished {
            return Ok(false);
        }
        if inner.pos > 0 {
            inner.buf.drain(..inner.pos);
            inner.pos = 0;
        }
        if inner.buf.len() >= inner.cap {
            if inner.cap >= self.max_window {
                return Err(OasisError::RecordTooLarge {
                    offset: inner.offset,
                    limit: self.max_window as u64,
                });
            }
            inner.cap = inner.cap.saturating_mul(2).min(self.max_window);
        }
        let before = inner.buf.len();
        inner.fill(&self.data)?;
        self.peak_window = self.peak_window.max(inner.buf.len());
        Ok(inner.buf.len() > before)
    }

    /// Unread bytes in the window of the open CBLOCK; 0 when none is open.
    pub fn window_remaining(&self) -> usize {
        self.inner.as_ref().map_or(0, |i| i.buf.len() - i.pos)
    }

    /// True while the open CBLOCK has bytes that are not inflated yet.
    pub fn cblock_has_more(&self) -> bool {
        self.inner.as_ref().is_some_and(|i| !i.finished)
    }

    /// The most bytes the inflate window has held at once.
    #[doc(hidden)]
    pub fn peak_window(&self) -> usize {
        self.peak_window
    }

    /// A cursor over the unread bytes of the current source: the open CBLOCK, else the file.
    fn cursor(&self) -> Cursor<'_> {
        match &self.inner {
            Some(i) => Cursor::pinned(&i.buf[i.pos..], i.offset),
            None => Cursor::new(&self.data[self.pos..], self.pos as u64),
        }
    }

    fn advance(&mut self, n: usize) {
        match &mut self.inner {
            Some(i) => i.pos += n,
            None => self.pos += n,
        }
    }

    /// Runs `f`, and while it fails with `Truncated` inside a CBLOCK that has more to inflate,
    /// grows the window and runs it again. `f` must not change anything but its result.
    fn with_window<T>(&mut self, f: impl Fn(&Self) -> Result<T>) -> Result<T> {
        loop {
            let err = match f(self) {
                Err(e @ OasisError::Truncated { .. }) if self.inner.is_some() => e,
                other => return other,
            };
            if !self.grow()? {
                return Err(err);
            }
        }
    }

    /// Moves to the next record: skips PAD, opens a CBLOCK that starts here, closes one that is
    /// used up, and reads END. Returns the next record's id, the length of the id and its
    /// offset, or `None` once END has been read.
    fn ahead(&mut self) -> Result<Option<(u64, usize, u64)>> {
        if self.done {
            return Ok(None);
        }
        loop {
            if self.inner.is_none() {
                self.sign(None);
            }
            if self.cursor().is_empty() {
                if self.inner.is_none() {
                    return Err(OasisError::Truncated {
                        offset: self.data.len() as u64,
                    });
                }
                if !self.grow()? {
                    self.inner = None;
                }
                continue;
            }
            let (id, id_len, offset) = self.with_window(|r| {
                let mut cur = r.cursor();
                let offset = cur.offset();
                let id = cur.uint()?;
                Ok((id, cur.pos(), offset))
            })?;
            let in_cblock = self.inner.is_some();
            match id {
                0 => self.advance(id_len),
                1 | 2 | 13 | 14 if in_cblock => {
                    return Err(OasisError::InvalidValue {
                        offset,
                        what: "START, END or CELL inside a CBLOCK (section 35.4)",
                    });
                }
                1 => {
                    return Err(OasisError::InvalidValue {
                        offset,
                        what: "START after START",
                    });
                }
                2 => {
                    self.read_end()?;
                    return Ok(None);
                }
                34 => match &self.inner {
                    Some(inner) => {
                        return Err(OasisError::NestedCblock {
                            offset: inner.offset,
                        });
                    }
                    None => self.read_cblock()?,
                },
                3..=33 => return Ok(Some((id, id_len, offset))),
                _ => return Err(OasisError::UnknownRecord { offset, id }),
            }
        }
    }

    /// Reads and checks END (§14). It must be exactly 256 bytes and the last bytes of the file.
    /// A reader made by `at` only marks the end, as it has not seen START.
    fn read_end(&mut self) -> Result<()> {
        let start = self.pos;
        self.end_start = start as u64;
        if !self.check_end {
            self.pos = self.data.len();
            self.done = true;
            return Ok(());
        }
        let mut cur = Cursor::new(&self.data[start..], start as u64);
        cur.uint()?;
        let table = if self.offsets_in_end {
            Some(read_table_offsets(&mut cur)?)
        } else {
            None
        };
        cur.bstring()?;
        let scheme_offset = cur.offset();
        let scheme = cur.uint()?;
        let signed_len = start + cur.pos();
        let sig_len = match scheme {
            0 => 0,
            1 | 2 => 4,
            _ => {
                return Err(OasisError::InvalidValue {
                    offset: scheme_offset,
                    what: "validation scheme",
                });
            }
        };
        let signature = cur.bytes(sig_len)?;
        if cur.pos() != END_LEN {
            return Err(OasisError::InvalidValue {
                offset: start as u64,
                what: "END record length",
            });
        }
        if start + END_LEN != self.data.len() {
            return Err(OasisError::InvalidValue {
                offset: (start + END_LEN) as u64,
                what: "bytes after END",
            });
        }
        if self.verify && sig_len == 4 {
            // The signature covers everything from the START record id to the validation
            // scheme integer inclusive (§14.4.2, §14.5.1). gdstk, an independent writer, starts
            // at the first byte of the file instead (the draft's sample program in A1-1 also
            // reads the whole file), so that extent is accepted too. The reported `actual` is
            // the one for the extent the draft text names.
            let expected =
                u32::from_le_bytes([signature[0], signature[1], signature[2], signature[3]]);
            self.sign(Some(signed_len));
            let (actual, from_magic) = self.signature.finish(scheme);
            if expected != actual && expected != from_magic {
                return Err(OasisError::Validation { expected, actual });
            }
        }
        if table.is_some() {
            self.table_offsets = table;
        }
        self.pos = start + END_LEN;
        self.done = true;
        Ok(())
    }

    /// Reads the header of a CBLOCK (§35) at the current position and opens it: the first
    /// window is inflated now, the rest as the window is refilled.
    fn read_cblock(&mut self) -> Result<()> {
        self.cblock_seen = true;
        let offset = self.pos as u64;
        let mut cur = self.cursor();
        cur.uint()?;
        let type_offset = cur.offset();
        let comp_type = cur.uint()?;
        let uncomp = cur.uint()?;
        let comp = cur.uint()?;
        if comp_type != 0 {
            return Err(OasisError::InvalidValue {
                offset: type_offset,
                what: "CBLOCK compression type",
            });
        }
        // Checked before any allocation or inflation, against the declared size.
        let bound = comp.saturating_mul(MAX_RATIO).saturating_add(RATIO_SLACK);
        if uncomp > bound || uncomp > self.budget {
            return Err(OasisError::CblockTooLarge {
                offset,
                declared: uncomp,
            });
        }
        let comp_start = self.pos + cur.pos();
        cur.bytes(comp)?;
        let consumed = cur.pos();
        let cap = uncomp
            .min(INITIAL_WINDOW)
            .min(self.max_window as u64)
            .max(1) as usize;
        let mut inner = Inner {
            buf: Vec::new(),
            pos: 0,
            cap,
            offset,
            dec: Decompress::new(false),
            comp_pos: comp_start,
            comp_end: comp_start + comp as usize,
            declared: uncomp,
            produced: 0,
            finished: false,
        };
        inner.fill(&self.data)?;
        self.peak_window = self.peak_window.max(inner.buf.len());
        self.budget -= uncomp;
        self.pos += consumed;
        self.inner = Some(inner);
        Ok(())
    }
}

impl Inner {
    /// Inflates into the free part of the window, up to `cap`, until the window is full or the
    /// deflate stream ends. One byte past the declared size is allowed through so that a stream
    /// that runs long is seen as such.
    fn fill(&mut self, data: &[u8]) -> Result<()> {
        let bad = |what| OasisError::InvalidValue {
            offset: self.offset,
            what,
        };
        while !self.finished && self.buf.len() < self.cap {
            let left = self.declared + 1 - self.produced;
            let room = usize::try_from(left).map_or(self.cap - self.buf.len(), |left| {
                (self.cap - self.buf.len()).min(left)
            });
            if room == 0 {
                break;
            }
            let at = self.buf.len();
            self.buf.reserve_exact(room);
            self.buf.resize(at + room, 0);
            let (in_before, out_before) = (self.dec.total_in(), self.dec.total_out());
            let status = self.dec.decompress(
                &data[self.comp_pos..self.comp_end],
                &mut self.buf[at..],
                FlushDecompress::None,
            );
            let read = (self.dec.total_in() - in_before) as usize;
            let wrote = (self.dec.total_out() - out_before) as usize;
            self.buf.truncate(at + wrote);
            self.comp_pos += read;
            self.produced += wrote as u64;
            let status = status.map_err(|_| bad("CBLOCK deflate data"))?;
            if self.produced > self.declared {
                return Err(OasisError::CblockLength {
                    offset: self.offset,
                    declared: self.declared,
                    actual: self.produced,
                });
            }
            match status {
                Status::StreamEnd => {
                    if self.produced != self.declared {
                        return Err(OasisError::CblockLength {
                            offset: self.offset,
                            declared: self.declared,
                            actual: self.produced,
                        });
                    }
                    self.finished = true;
                }
                Status::Ok | Status::BufError => {
                    if read == 0 && wrote == 0 {
                        // The compressed data ran out before the stream ended.
                        return Err(bad("CBLOCK deflate data"));
                    }
                }
            }
        }
        Ok(())
    }
}

/// The inflation cap for an input of `bytes` (see `ReadOptions::max_inflated_bytes`).
fn inflation_cap(bytes: &[u8], opts: &ReadOptions) -> u64 {
    opts.max_inflated_bytes.min(
        opts.inflate_base
            .saturating_add(opts.max_inflation_ratio.saturating_mul(bytes.len() as u64)),
    )
}

/// Reads the START record of `bytes` (§13) without going further. A gzip-wrapped input is
/// inflated first, with the default limit.
pub fn read_start(bytes: &[u8]) -> Result<StartInfo> {
    RecordReader::new(bytes, ReadOptions::default()).map(|(_, info)| info)
}

/// Inflates the whole of a gzip-wrapped input within the cap `opts` sets
/// ([`ReadOptions::max_inflated_bytes`], and `inflate_base` plus `max_inflation_ratio` per
/// compressed byte), whatever format it wraps. Past the cap it is [`OasisError::GzipTooLarge`].
pub fn inflate(bytes: &[u8], opts: &ReadOptions) -> Result<Vec<u8>> {
    inflate_gzip(bytes, inflation_cap(bytes, opts))
}

/// Inflates every member of a gzip stream (RFC 1952). Zero bytes after the last member are
/// padding and ignored, as `gzip -d` tolerates them; any other bytes that do not form another
/// member are an error rather than silently dropped data.
fn inflate_gzip(bytes: &[u8], limit: u64) -> Result<Vec<u8>> {
    let bad = || OasisError::InvalidValue {
        offset: 0,
        what: "gzip data",
    };
    let mut out = Vec::new();
    // The ISIZE trailer of the last member says how much it inflates to (modulo 2^32). It is
    // untrusted, so it only sizes the first reservation, and never past the cap: a buffer that
    // starts the right size does not double its way up and sit at twice the data.
    if let Some(trailer) = bytes.last_chunk::<4>() {
        let hint = u64::from(u32::from_le_bytes(*trailer)).min(limit);
        out.reserve_exact(usize::try_from(hint).unwrap_or(0));
    }
    let mut rest = bytes;
    while !rest.is_empty() && (out.is_empty() || rest.iter().any(|&b| b != 0)) {
        let left = limit.saturating_add(1) - out.len() as u64;
        GzDecoder::new(&mut rest)
            .take(left)
            .read_to_end(&mut out)
            .map_err(|_| bad())?;
        if out.len() as u64 > limit {
            return Err(OasisError::GzipTooLarge { limit });
        }
    }
    Ok(out)
}

/// The fields of START after its record id (§13.1 to §13.5).
fn read_start_body(c: &mut Cursor) -> Result<(String, f64, bool, Option<TableOffsets>)> {
    let version_at = c.offset();
    let version = c.astring()?;
    if version != "1.0" {
        return Err(OasisError::InvalidValue {
            offset: version_at,
            what: "version string",
        });
    }
    let unit_at = c.offset();
    let unit = c.real()?;
    if !unit.is_finite() || unit <= 0.0 {
        return Err(OasisError::InvalidValue {
            offset: unit_at,
            what: "unit",
        });
    }
    let flag_at = c.offset();
    match c.uint()? {
        0 => Ok((version, unit, false, Some(read_table_offsets(c)?))),
        1 => Ok((version, unit, true, None)),
        _ => Err(OasisError::InvalidValue {
            offset: flag_at,
            what: "offset-flag",
        }),
    }
}

pub(crate) fn read_table_offsets(c: &mut Cursor) -> Result<TableOffsets> {
    let mut pair = || -> Result<(bool, u64)> {
        let at = c.offset();
        let strict = match c.uint()? {
            0 => false,
            1 => true,
            _ => {
                return Err(OasisError::InvalidValue {
                    offset: at,
                    what: "table strictness flag",
                });
            }
        };
        Ok((strict, c.uint()?))
    };
    Ok(TableOffsets {
        cellname: pair()?,
        textstring: pair()?,
        propname: pair()?,
        propstring: pair()?,
        layername: pair()?,
        xname: pair()?,
    })
}

fn read_interval(c: &mut Cursor) -> Result<Interval> {
    let at = c.offset();
    Ok(match c.uint()? {
        0 => Interval::All,
        1 => Interval::UpTo(c.uint()?),
        2 => Interval::From(c.uint()?),
        3 => Interval::Exact(c.uint()?),
        4 => {
            let a = c.uint()?;
            Interval::Range(a, c.uint()?)
        }
        _ => {
            return Err(OasisError::InvalidValue {
                offset: at,
                what: "interval type",
            });
        }
    })
}

/// A PROPERTY record body (§31.3 to §31.5).
fn read_property(c: &mut Cursor, max_values: u64) -> Result<PropertyBody> {
    let info_at = c.offset();
    let info = c.u8()?;
    let count_field = u64::from(info >> 4);
    let has_list = info & 0x08 == 0; // V = 0: the record carries its own value list
    let explicit_name = info & 0x04 != 0; // C
    let by_ref = info & 0x02 != 0; // N
    let standard = info & 0x01 != 0; // S
    let name = if explicit_name {
        Some(if by_ref {
            PropNameField::Ref(c.uint()?)
        } else {
            PropNameField::Name(c.nstring()?)
        })
    } else {
        None
    };
    let values = if has_list {
        let count = if count_field == 15 {
            c.uint()?
        } else {
            count_field
        };
        // Every value takes at least one byte, so the count cannot exceed what is left.
        c.clone().bytes(count)?;
        // The count is charged against the model budget before anything is allocated or decoded
        // (the property itself is charged again, exactly, once it is built).
        if count > max_values {
            return Err(OasisError::ModelTooLarge {
                offset: info_at,
                limit: max_values.saturating_mul(std::mem::size_of::<PropValue>() as u64),
            });
        }
        let mut values = Vec::with_capacity(count as usize);
        for _ in 0..count {
            values.push(read_prop_value(c)?);
        }
        Some(values)
    } else {
        if count_field != 0 {
            return Err(OasisError::InvalidValue {
                offset: info_at,
                what: "value count with V set",
            });
        }
        None
    };
    Ok(PropertyBody {
        standard,
        name,
        values,
    })
}

/// Decodes the body of every record that does not depend on modal variables.
fn read_body(c: &mut Cursor, id: u64, max_property_values: u64) -> Result<Body<'static>> {
    let numbered = |c: &mut Cursor, explicit: bool| -> Result<Option<u64>> {
        if explicit {
            Ok(Some(c.uint()?))
        } else {
            Ok(None)
        }
    };
    Ok(match id {
        3 | 4 => Body::CellName {
            name: c.nstring()?,
            number: numbered(c, id == 4)?,
        },
        5 | 6 => Body::TextString {
            text: c.astring()?,
            number: numbered(c, id == 6)?,
        },
        7 | 8 => Body::PropName {
            name: c.nstring()?,
            number: numbered(c, id == 8)?,
        },
        9 | 10 => Body::PropString {
            value: c.bstring()?.to_vec(),
            number: numbered(c, id == 10)?,
        },
        11 | 12 => Body::LayerName {
            name: c.nstring()?,
            text: id == 12,
            layer: read_interval(c)?,
            datatype: read_interval(c)?,
        },
        13 => Body::Cell(CellRef::Number(c.uint()?)),
        14 => Body::Cell(CellRef::Name(c.nstring()?)),
        15 => Body::XyAbsolute,
        16 => Body::XyRelative,
        28 => Body::Property(read_property(c, max_property_values)?),
        29 => Body::PropertyRepeat,
        30 | 31 => Body::XName {
            attribute: c.uint()?,
            value: c.bstring()?.to_vec(),
            number: numbered(c, id == 31)?,
        },
        32 => Body::XElement {
            attribute: c.uint()?,
            data: c.bstring()?.to_vec(),
        },
        _ => unreachable!("read_body is only called for ids with a fixed layout"),
    })
}
