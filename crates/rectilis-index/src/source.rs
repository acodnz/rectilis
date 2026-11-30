// SPDX-License-Identifier: MIT OR Apache-2.0
//! Source adapters: a GDSII or OASIS file as one stream of [`SourceEvent`] values, so the index
//! builder never sees a format model.
//!
//! A cell is `CellStart`, its shapes, texts and instances, then `CellEnd`. An error ends the
//! stream without a `CellEnd` for the cell it struck, so a partial cell is never presented as
//! complete; this matters for OASIS, where a deflate error in a CBLOCK can surface after elements
//! from the start of the same CBLOCK were delivered (`OasisStream` inflates lazily).
//!
//! Conversion rules, with 64 segments for round path ends and for circles:
//! - GDSII `Boundary` and `Box` become a [`Geometry::Rect`] when axis-aligned, else a polygon
//!   with a repeated closing point dropped. Fewer than three distinct points is skipped and
//!   counted. A `Path` becomes its outline; a path that cannot be outlined is skipped and
//!   counted. `Aref` becomes an instance with its repetition. Absolute magnification and angle
//!   flags are ignored. `Node` is skipped and counted.
//! - OASIS shapes come from `outline_of`, paths through `outline_path` with the stored
//!   extensions. `XGeometry` and the contents of XNAME and XELEMENT are skipped and counted.
//!
//! OASIS names stay [`CellName::Number`] where the file used reference numbers, because a name
//! record may follow the elements that use it; [`ScanTables`] carries the tables to resolve them.

use std::io::Read;
use std::ops::Range;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use flate2::read::MultiGzDecoder;
use rectilis_gds::{
    ElementIter, GdsError, LibraryHeader, Path as GdsPath, StructureSpan, scan_structures,
};
use rectilis_geom::{PathSpec, Point, Polygon, Rect, outline_path, round_points};
use rectilis_oasis::{
    CellRef, Element, FileFeatures, LayerName, NameEntry, NameRef, NameTable, NameTables,
    OasisError, OasisStream, Outline, ReadOptions, Repetition, SBoundingBox, StreamItem,
    aref_repetition, outline_of, probe, read_strict_tables,
};

use crate::error::IndexError;
use crate::format::SourceKind;
use crate::model::{Geometry, LayerKey, Placement, PropertyRef, Rep, Shape};
use crate::properties::{
    Property as IndexProperty, PropertyTables, PropertyValue, RawName, RawProperty, RawValue,
};

/// What reading a source returns.
pub type Result<T> = std::result::Result<T, IndexError>;

thread_local! {
    static SCANS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static REACHED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Notes how far into the source this thread's read of a cell or scan has got, for the build to
/// tell its observer (see `BuildObserver::shape_boxes`). A thread reads one thing at a time and
/// the sink runs on the reading thread, so the figure is the reader's own.
fn note_reached(offset: u64) {
    REACHED.with(|r| r.set(offset));
}

/// The offset the last item read on this thread ended at: the position of the stream for OASIS
/// (that of the open CBLOCK while inside one; an offset into the inflated stream for a
/// gzip-wrapped file, so it can pass the file's length), the start or end of the structure for
/// GDSII.
pub(crate) fn reached() -> u64 {
    REACHED.with(std::cell::Cell::get)
}

/// How many times `Source::scan` has run on this thread. Only for tests.
#[doc(hidden)]
pub fn scan_count() -> u64 {
    SCANS.with(std::cell::Cell::get)
}

/// What a `Source`, and every other `Source` sharing its counters, has read. See
/// [`ReadCounters`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReadCounts {
    /// Calls of `read_cell` and `read_cell_untabled`, whatever they returned.
    pub cells_read: u64,
    /// Calls of `scan`: passes over the whole file.
    pub sequential_scans: u64,
    /// Calls of `read_cell` on a non-strict or gzip-wrapped OASIS file, which must never be read
    /// in pieces (the patent boundary in `CONTRIBUTING.md`): tests assert this stays 0.
    pub non_strict_cell_reads: u64,
}

/// Counters a `Source` bumps from any thread. `Source::open` makes a fresh set; `open_counted`
/// shares one, so the skeleton, which opens a `Source` per query, can count over all of them.
/// Plain atomics rather than thread-locals, so a count includes work done on other threads.
#[derive(Debug, Default)]
pub struct ReadCounters {
    cells_read: AtomicU64,
    sequential_scans: AtomicU64,
    non_strict_cell_reads: AtomicU64,
}

impl ReadCounters {
    /// A copy of the current counts.
    pub fn counts(&self) -> ReadCounts {
        ReadCounts {
            cells_read: self.cells_read.load(Ordering::Relaxed),
            sequential_scans: self.sequential_scans.load(Ordering::Relaxed),
            non_strict_cell_reads: self.non_strict_cell_reads.load(Ordering::Relaxed),
        }
    }
}

/// The least memory the tables of a build are allowed, whatever the budget, so that the small
/// budgets of tests and of library callers can build small layouts.
pub const TABLE_FLOOR: u64 = 16 << 20;

/// What the per-cell and per-name tables of a build may hold at once under `memory_budget`: three
/// quarters of it. Tiling is sized from what is left (see `build`), and so are the instances of
/// one cell (see `build::instances`).
pub fn table_limit(memory_budget: u64) -> u64 {
    (memory_budget / 4 * 3).max(TABLE_FLOOR)
}

/// The error for a table of `what` that needs `need` bytes where `memory_budget` allows `limit`.
pub fn tables_over_budget(
    what: &'static str,
    need: u64,
    limit: u64,
    memory_budget: u64,
) -> IndexError {
    // The tables may take three quarters of the budget.
    let suggested = (need / 3 * 4 + 4).div_ceil(1 << 20).saturating_mul(1 << 20);
    IndexError::TablesOverBudget {
        what,
        more_than: false,
        need,
        limit,
        budget: memory_budget,
        suggested,
    }
}

/// The error for a table that stopped loading at `limit`, with no way to say how much more it
/// needs: the suggestion is twice the budget.
pub fn tables_past_limit(what: &'static str, limit: u64, memory_budget: u64) -> IndexError {
    IndexError::TablesOverBudget {
        what,
        more_than: true,
        need: limit,
        limit,
        budget: memory_budget,
        suggested: memory_budget.saturating_mul(2).max(TABLE_FLOOR),
    }
}

/// A strict OASIS cellname with the box its `S_BOUNDING_BOX` gives, when it gives one.
pub type StrictBox = (String, Option<Rect>);

/// A strict OASIS cellname with the offset of its CELL record; `None` for a name never defined.
pub type StrictCell = (String, Option<u64>);

/// Segments per full circle for round path ends and for CIRCLE elements.
const ROUND_SEGMENTS: u32 = 64;
const CIRCLE_SEGMENTS: u32 = 64;

const OASIS_MAGIC: &[u8; 13] = b"%SEMI-OASIS\r\n";

/// A cell, text or other name: in place, or a reference number into a table that scanning
/// returns in [`ScanTables`].
#[derive(Clone, Debug, PartialEq)]
pub enum CellName {
    /// The name itself, given in place.
    Name(String),
    /// A reference number into the matching table.
    Number(u64),
}

/// A text label before its string is interned. `string` is a TEXTSTRING number when the OASIS
/// file used one.
#[derive(Clone, Debug, PartialEq)]
pub struct TextRaw {
    /// Which layer and texttype it is on.
    pub key: LayerKey,
    /// The text, or the number of the table entry that holds it.
    pub string: CellName,
    /// Where it sits.
    pub at: Point,
    /// The repetition that copies it, if it has one.
    pub rep: Option<Rep>,
    /// Where its properties are, when it has any.
    pub properties: Option<PropertyRef>,
}

/// An instance before its child is resolved to a cell.
#[derive(Clone, Debug, PartialEq)]
pub struct InstanceRaw {
    /// The placed cell's name, or the number of the table entry that holds it.
    pub child: CellName,
    /// Where and how it sits.
    pub placement: Placement,
    /// The repetition that copies it, if it has one.
    pub rep: Option<Rep>,
    /// Where its properties are, when it has any.
    pub properties: Option<PropertyRef>,
}

#[derive(Clone, Debug, PartialEq)]
/// One thing a scan of a source reports, in the order the file holds it.
pub enum SourceEvent {
    /// `offset` is where the cell's bytes start: the BGNSTR record, or the CELL record (that of
    /// its CBLOCK if it were inside one, which the reader refuses).
    CellStart {
        /// The cell's name, or the number of the table entry that holds it.
        name: CellName,
        /// Where the cell's bytes start.
        offset: u64,
    },
    /// A shape of the cell being read.
    Shape(Shape),
    /// A text label of it.
    Text(TextRaw),
    /// A cell it places.
    Instance(InstanceRaw),
    /// The properties of the cell (`owner` `None`, straight after its `CellStart`) or of the
    /// element just delivered, whose `properties` field holds `owner`.
    Properties {
        /// The element they belong to, or `None` for the cell.
        owner: Option<PropertyRef>,
        /// The properties, in file order.
        list: Vec<RawProperty>,
    },
    /// `end` is the byte after the cell's last record for GDSII. For OASIS it is the offset of
    /// the record that ends the cell (see `StreamItem::CellEnd`).
    CellEnd {
        /// Where the cell's bytes end.
        end: u64,
    },
}

/// What a scan left out.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "json", derive(serde::Serialize))]
pub struct SkipCounts {
    /// Shapes with fewer than three distinct points, or an outline that cannot be drawn.
    pub degenerate_shapes: u64,
    /// OASIS XGEOMETRY elements.
    pub xgeometry: u64,
    /// GDSII NODE elements.
    pub nodes: u64,
    /// OASIS XNAME and XELEMENT records.
    pub extensions: u64,
}

/// What a scan found outside the cells.
#[derive(Clone, Debug)]
pub struct ScanTables {
    /// The OASIS cellname table as (name, reference number); empty for GDSII.
    pub cells: Vec<(String, u64)>,
    /// The OASIS textstring table as (reference number, string); empty for GDSII.
    pub texts: Vec<(u64, String)>,
    /// The OASIS LAYERNAME records, as read; empty for GDSII.
    pub layer_names: Vec<LayerName>,
    /// Metres per database unit: the physical size of one coordinate step.
    pub meters_per_dbu: f64,
    /// User units per database unit, as the file declares them.
    pub user_units_per_dbu: f64,
    /// The file holds at least one OASIS CBLOCK.
    pub cblock_seen: bool,
    /// What the scan passed over because this engine does not keep it.
    pub skipped: SkipCounts,
    /// What the name tables of the scan hold, by the same estimate that bounds them.
    pub name_bytes: u64,
    /// The file's own properties (OASIS only), in file order.
    pub file_properties: Vec<RawProperty>,
    /// The PROPNAME and PROPSTRING tables, to resolve properties that name them by number.
    pub property_tables: PropertyTables,
}

/// What reading one cell skipped and saw.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CellReadInfo {
    /// What reading the cell passed over.
    pub skipped: SkipCounts,
    /// The cell's data came out of a CBLOCK (always false for GDSII).
    pub cblock_seen: bool,
}

/// Where events go. An error stops the pass and is returned from it.
pub type Sink<'s> = dyn FnMut(SourceEvent) -> Result<()> + 's;

/// The name tables of an OASIS source, once read, and the memory budget they are charged to.
#[doc(hidden)]
pub struct NameState {
    tables: OnceLock<NameTables>,
    /// Unlimited unless the build sets it.
    budget: AtomicU64,
}

impl Default for NameState {
    fn default() -> NameState {
        NameState {
            tables: OnceLock::new(),
            budget: AtomicU64::new(u64::MAX),
        }
    }
}

impl NameState {
    fn get(&self) -> Option<&NameTables> {
        self.tables.get()
    }

    fn set(&self, t: NameTables) {
        let _ = self.tables.set(t);
    }

    fn get_or_init(&self, f: impl FnOnce() -> NameTables) -> &NameTables {
        self.tables.get_or_init(f)
    }
}

/// What `strict_cell_numbers` returns: the cellname table, and the bytes the tables are estimated
/// to hold.
pub type CellNumbers = (Vec<(String, u64)>, u64);

/// The first two bytes of a gzip stream (RFC 1952).
const GZIP_MAGIC: &[u8; 2] = &[0x1F, 0x8B];

/// How much of a gzip-wrapped file `Source::open` inflates to tell GDSII from OASIS, and to read
/// a GDSII library's header from without inflating the rest.
const GZIP_HEAD: u64 = 64 << 10;

/// A GDSII stream that arrived gzip-wrapped: the head inflated at open, and the whole stream once
/// something reads past it.
#[doc(hidden)]
pub struct GzipStream {
    head: Vec<u8>,
    read: ReadOptions,
    whole: OnceLock<Vec<u8>>,
}

/// A GDSII or OASIS file, opened for scanning. Either may arrive gzip-wrapped; the format is
/// told from the inflated bytes.
pub enum Source<'a> {
    /// A GDSII stream.
    Gds {
        /// The file's bytes, mapped.
        bytes: &'a [u8],
        /// The stream inside, when `bytes` is a gzip wrapper round it.
        gzip: Option<Box<GzipStream>>,
        /// What the reads of this source have cost so far.
        counters: Arc<ReadCounters>,
    },
    /// An OASIS file.
    Oasis {
        /// The file's bytes, mapped.
        bytes: &'a [u8],
        /// What the file's own header says it holds.
        features: FileFeatures,
        /// The limits a read of it is held to.
        read: ReadOptions,
        /// The name tables of a strict file, read on first use and shared by `read_cell`.
        tables: Box<NameState>,
        /// What the reads of this source have cost so far.
        counters: Arc<ReadCounters>,
    },
}

impl<'a> Source<'a> {
    /// GDSII when the first record is HEADER; OASIS by its 13 magic bytes (§6.4). A gzip wrapper
    /// is looked inside: GDSII when the first record of what it inflates to is HEADER, else
    /// OASIS. Anything else is `Unsupported("not a GDSII or OASIS file")`.
    pub fn open(bytes: &'a [u8], read: &ReadOptions) -> Result<Source<'a>> {
        Source::open_counted(bytes, read, Arc::new(ReadCounters::default()))
    }

    /// As `open`, counting into `counters`, which other sources may share.
    #[doc(hidden)]
    pub fn open_counted(
        bytes: &'a [u8],
        read: &ReadOptions,
        counters: Arc<ReadCounters>,
    ) -> Result<Source<'a>> {
        let starts_gds = |b: &[u8]| {
            matches!(
                rectilis_gds::records(b).next(),
                Some(Ok(r)) if r.rtype == rectilis_gds::RecordType::Header
            )
        };
        if starts_gds(bytes) {
            return Ok(Source::Gds {
                bytes,
                gzip: None,
                counters,
            });
        }
        let gzip = bytes.starts_with(GZIP_MAGIC);
        if gzip {
            // A damaged stream keeps what inflated before the damage; when that is not GDSII,
            // the OASIS probe below reports the damage.
            let mut head = Vec::new();
            let _ = MultiGzDecoder::new(bytes)
                .take(GZIP_HEAD)
                .read_to_end(&mut head);
            if starts_gds(&head) {
                return Ok(Source::Gds {
                    bytes,
                    gzip: Some(Box::new(GzipStream {
                        head,
                        read: *read,
                        whole: OnceLock::new(),
                    })),
                    counters,
                });
            }
        }
        if gzip || bytes.starts_with(OASIS_MAGIC) {
            let features = probe(bytes, read).map_err(gzip_too_large)?;
            return Ok(Source::Oasis {
                bytes,
                features,
                read: *read,
                tables: Box::new(NameState::default()),
                counters,
            });
        }
        Err(IndexError::Unsupported(
            "not a GDSII or OASIS file".to_string(),
        ))
    }

    /// What this source, and every source sharing its counters, has read so far.
    pub fn read_counts(&self) -> ReadCounts {
        self.counters().counts()
    }

    fn counters(&self) -> &ReadCounters {
        match self {
            Source::Gds { counters, .. } | Source::Oasis { counters, .. } => counters,
        }
    }

    /// The file is a gzip wrapper, inflated whole to be read: no cell of it can be read on its
    /// own without inflating everything before it.
    pub fn is_gzip(&self) -> bool {
        match self {
            Source::Gds { gzip, .. } => gzip.is_some(),
            Source::Oasis { features, .. } => features.gzip,
        }
    }

    /// The GDSII stream: the mapped bytes, or what a gzip wrapper inflates to (once, within the
    /// reader's cap). `None` for OASIS.
    pub fn gds_stream(&self) -> Result<Option<&[u8]>> {
        match self {
            Source::Gds {
                bytes, gzip: None, ..
            } => Ok(Some(bytes)),
            Source::Gds {
                bytes,
                gzip: Some(z),
                ..
            } => {
                if z.whole.get().is_none() {
                    let whole = rectilis_oasis::inflate(bytes, &z.read).map_err(gzip_too_large)?;
                    let _ = z.whole.set(whole);
                }
                Ok(z.whole.get().map(Vec::as_slice))
            }
            Source::Oasis { .. } => Ok(None),
        }
    }

    /// A GDSII library's name and units, from the records before its first structure, without
    /// reading the structures or inflating more of a gzip wrapper than `open` did. `None` for
    /// OASIS.
    pub fn gds_header(&self) -> Result<Option<LibraryHeader>> {
        let head = match self {
            Source::Gds {
                bytes, gzip: None, ..
            } => *bytes,
            Source::Gds { gzip: Some(z), .. } => &z.head,
            Source::Oasis { .. } => return Ok(None),
        };
        let mut name = None;
        for record in rectilis_gds::records(head) {
            let r = record?;
            match r.rtype {
                rectilis_gds::RecordType::LibName => name = Some(r.ascii()?),
                rectilis_gds::RecordType::Units => {
                    let v = r.real8s()?;
                    let [user, meters] = v[..] else {
                        return Err(GdsError::InvalidValue {
                            offset: r.offset,
                            what: "UNITS must hold two real values",
                        }
                        .into());
                    };
                    return Ok(Some(LibraryHeader {
                        name: name.unwrap_or_default(),
                        user_units_per_dbu: user,
                        meters_per_dbu: meters,
                    }));
                }
                rectilis_gds::RecordType::BgnStr | rectilis_gds::RecordType::EndLib => break,
                _ => {}
            }
        }
        Err(GdsError::MissingRecord {
            offset: 0,
            expected: rectilis_gds::RecordType::Units,
        }
        .into())
    }

    /// Which format this source is in.
    pub fn kind(&self) -> SourceKind {
        match self {
            Source::Gds { .. } => SourceKind::Gds,
            Source::Oasis { .. } => SourceKind::Oasis,
        }
    }

    /// Charges the name tables this source keeps to a build under `memory_budget`: they may take
    /// half of what the build's tables may (see [`table_limit`]), and a file whose tables need
    /// more is refused with [`IndexError::TablesOverBudget`].
    pub fn with_memory_budget(self, budget: u64) -> Source<'a> {
        if let Source::Oasis { tables, .. } = &self {
            tables.budget.store(budget, Ordering::Relaxed);
        }
        self
    }

    /// The most the name tables may hold, and the budget it comes from.
    fn name_cap(&self) -> (u64, u64) {
        match self {
            Source::Oasis { tables, .. } => {
                let budget = tables.budget.load(Ordering::Relaxed);
                (table_limit(budget) / 2, budget)
            }
            Source::Gds { .. } => (u64::MAX, u64::MAX),
        }
    }

    /// Refuses a gzip-wrapped file whose compressed size is over `memory_budget / 8`, because
    /// it is inflated whole; the message names `gunzip` as the way out.
    pub fn check_inflatable(&self, memory_budget: u64) -> Result<()> {
        let (Source::Gds { bytes, .. } | Source::Oasis { bytes, .. }) = self;
        let limit = memory_budget / 8;
        if self.is_gzip() && bytes.len() as u64 > limit {
            return Err(IndexError::Unsupported(format!(
                "gzip-wrapped file of {} bytes is inflated whole and is over the limit of \
                 {limit} bytes (memory_budget / 8); decompress it with gunzip and use the result",
                bytes.len()
            )));
        }
        Ok(())
    }

    /// The name tables of a strict-mode OASIS file; `None` for any other source.
    fn strict_tables(&self) -> Result<Option<&NameTables>> {
        let Source::Oasis {
            bytes,
            features,
            read,
            tables,
            ..
        } = self
        else {
            return Ok(None);
        };
        if !features.strict || features.gzip {
            return Ok(None);
        }
        if let Some(t) = tables.get() {
            return Ok(Some(t));
        }
        // The tables share the model budget of the reader; a build's share of its memory budget
        // replaces it when that is smaller.
        let (cap, budget) = self.name_cap();
        let whole = read.max_model_bytes.saturating_add(
            read.model_bytes_per_input_byte
                .saturating_mul(bytes.len() as u64),
        );
        let read = ReadOptions {
            max_model_bytes: whole.min(cap),
            model_bytes_per_input_byte: 0,
            ..*read
        };
        let loaded = read_strict_tables(bytes, features, &read).map_err(|e| match e {
            OasisError::ModelTooLarge { limit, .. } if limit == cap => {
                tables_past_limit("OASIS name tables", cap, budget)
            }
            other => other.into(),
        })?;
        Ok(Some(tables.get_or_init(|| loaded)))
    }

    /// The tables `scan` would return for a strict-mode OASIS file, read from the table regions
    /// alone, so reference numbers from `read_cell` can be resolved without a scan. `skipped` is
    /// empty and `cblock_seen` false (only reads of cells know). `None` for any other source.
    pub fn tables(&self) -> Result<Option<ScanTables>> {
        let (Some(t), Source::Oasis { features, .. }) = (self.strict_tables()?, self) else {
            return Ok(None);
        };
        Ok(Some(ScanTables {
            cells: t.cell_names().map(|(n, s)| (s.into_owned(), n)).collect(),
            texts: t.text_strings().map(|(n, s)| (n, s.to_string())).collect(),
            layer_names: t.layer_names().to_vec(),
            meters_per_dbu: 1e-6 / features.unit,
            user_units_per_dbu: 1.0 / features.unit,
            cblock_seen: false,
            skipped: SkipCounts::default(),
            name_bytes: 0,
            file_properties: Vec::new(),
            property_tables: property_tables(t),
        }))
    }

    /// The PROPNAME and PROPSTRING tables of a strict-mode file. `None` for any other source.
    pub fn strict_property_tables(&self) -> Result<Option<PropertyTables>> {
        Ok(self.strict_tables()?.map(property_tables))
    }

    /// The file's own properties, those directly after START (§31.8), as read. Empty for GDSII,
    /// which has none; a gzip-wrapped file's come from its `scan` instead, which inflates it.
    pub fn file_properties(&self) -> Result<Vec<RawProperty>> {
        let Source::Oasis {
            bytes,
            features,
            read,
            ..
        } = self
        else {
            return Ok(Vec::new());
        };
        if features.gzip {
            return Ok(Vec::new());
        }
        let (mut stream, _) = OasisStream::open(bytes, read)?;
        let mut out = Vec::new();
        while let Some(StreamItem::FileProperty(p)) = stream.next()? {
            out.push(raw_property(p));
        }
        Ok(out)
    }

    /// The cellname table of a strict-mode file as `(name, reference number)`, and the bytes the
    /// tables are estimated to hold. `None` for any other source.
    pub fn strict_cell_numbers(&self) -> Result<Option<CellNumbers>> {
        let Some(t) = self.strict_tables()? else {
            return Ok(None);
        };
        let cells: Vec<(String, u64)> = t.cell_names().map(|(n, s)| (s.into_owned(), n)).collect();
        // A cellname entry carries its S_CELL_OFFSET property, which about triples its cost.
        let held = cells
            .iter()
            .map(|(s, _)| entry_len_cost(s.len()) + 480)
            .sum::<u64>()
            + t.text_strings()
                .map(|(_, s)| entry_len_cost(s.len()))
                .sum::<u64>();
        Ok(Some((cells, held)))
    }

    /// The textstring entries of a strict-mode file whose reference number is in `used`, in
    /// table order. `None` for any other source.
    pub fn strict_text_strings(
        &self,
        used: &std::collections::HashSet<u64>,
    ) -> Result<Option<Vec<(u64, String)>>> {
        Ok(self.strict_tables()?.map(|t| {
            t.text_strings()
                .filter(|(n, _)| used.contains(n))
                .map(|(n, s)| (n, s.to_string()))
                .collect()
        }))
    }

    /// The LAYERNAME records of a strict-mode file in table order. `None` for any other source.
    pub fn strict_layer_names(&self) -> Result<Option<Vec<LayerName>>> {
        Ok(self.strict_tables()?.map(|t| t.layer_names().to_vec()))
    }

    /// `(meters_per_dbu, user_units_per_dbu)`. For GDSII this reads the record headers of the
    /// whole file once, as `gds_spans` does.
    pub fn units(&self) -> Result<(f64, f64)> {
        match self {
            Source::Gds { .. } => {
                let bytes = self.gds_stream()?.expect("a GDSII source");
                let (h, _) = scan_structures(bytes)?;
                Ok((h.meters_per_dbu, h.user_units_per_dbu))
            }
            Source::Oasis { features, .. } => Ok((1e-6 / features.unit, 1.0 / features.unit)),
        }
    }

    /// For a strict-mode OASIS file, every cellname in table order with the offset of its CELL
    /// record, `None` for a name the file does not define. `None` for any other source.
    pub fn strict_cells(&self) -> Result<Option<Vec<StrictCell>>> {
        match self.strict_tables()? {
            Some(t) => Ok(Some(t.cell_offsets()?)),
            None => Ok(None),
        }
    }

    /// For a strict-mode OASIS file, every cellname in table order with the box its
    /// `S_BOUNDING_BOX` property gives; `None` for a name without a usable one, or whose property
    /// says the cell is empty or the box unknown. `None` for any other source, so no
    /// `rectilis-oasis` type is exposed.
    #[doc(hidden)]
    pub fn strict_bounding_boxes(&self) -> Result<Option<Vec<StrictBox>>> {
        Ok(self.strict_tables()?.map(|t| {
            t.cell_bounding_boxes()
                .into_iter()
                .map(|(name, found)| {
                    let rect = match found {
                        Some(SBoundingBox::Known(r)) => Some(r),
                        Some(SBoundingBox::Empty | SBoundingBox::Unknown) | None => None,
                    };
                    (name, rect)
                })
                .collect()
        }))
    }

    /// For GDSII, every structure with its byte range. `None` for OASIS.
    pub fn gds_spans(&self) -> Result<Option<Vec<StructureSpan>>> {
        match self {
            Source::Gds { .. } => {
                let bytes = self.gds_stream()?.expect("a GDSII source");
                Ok(Some(scan_structures(bytes)?.1))
            }
            Source::Oasis { .. } => Ok(None),
        }
    }

    /// The one sequential pass over the whole file. OASIS name records are collected into the
    /// returned tables and are not events.
    pub fn scan(&self, sink: &mut Sink<'_>) -> Result<ScanTables> {
        SCANS.with(|c| c.set(c.get() + 1));
        self.counters()
            .sequential_scans
            .fetch_add(1, Ordering::Relaxed);
        match self {
            Source::Gds { .. } => {
                let bytes = self.gds_stream()?.expect("a GDSII source");
                let (header, spans) = scan_structures(bytes)?;
                let mut skipped = SkipCounts::default();
                for span in &spans {
                    gds_cell(bytes, &span.name, span.range.clone(), &mut skipped, sink)?;
                }
                Ok(ScanTables {
                    cells: Vec::new(),
                    texts: Vec::new(),
                    layer_names: Vec::new(),
                    meters_per_dbu: header.meters_per_dbu,
                    user_units_per_dbu: header.user_units_per_dbu,
                    cblock_seen: false,
                    skipped,
                    name_bytes: 0,
                    file_properties: Vec::new(),
                    property_tables: PropertyTables::default(),
                })
            }
            Source::Oasis {
                bytes,
                read,
                features,
                tables,
                ..
            } => {
                let (cap, budget) = self.name_cap();
                let (result, names) = scan_oasis(bytes, read, (cap, budget), sink)?;
                // A gzip file's offsets refer to inflated bytes, so its cells cannot be re-read.
                // A strict file loads its own tables (with layer names) on first use, so that
                // `tables` gives the same answer whether or not a scan ran.
                if !features.gzip && !features.strict {
                    tables.set(names);
                }
                Ok(result)
            }
        }
    }

    /// One cell, with what reading it skipped. GDSII: the structure `name` in `range`, checked
    /// against the name found there. OASIS: the cell `name` whose CELL record is at `range.start`
    /// (a strict file's `S_CELL_OFFSET`, or the `CellStart` offset a previous `scan` reported for
    /// any other file), checked against the name found there; `range.end` is unused. A CELL
    /// record is never inside a CBLOCK (section 35.4), so such an offset can be entered
    /// directly. Names stay as the scan delivered them. A file that is not strict is entered without name
    /// tables unless `scan` has run on this `Source`: an inline name is still checked, a reference
    /// number is not; a gzip-wrapped file cannot be
    /// read this way and is `Unsupported`.
    pub fn read_cell(
        &self,
        name: &str,
        range: Range<u64>,
        sink: &mut Sink<'_>,
    ) -> Result<CellReadInfo> {
        self.read_cell_with(name, range, true, sink)
    }

    /// As `read_cell`, but a strict file's name tables are not loaded for the name check: an
    /// inline name is compared and a reference number trusted, as for a file that is not strict.
    /// For callers whose offsets come from an index built from this exact source.
    pub fn read_cell_untabled(
        &self,
        name: &str,
        range: Range<u64>,
        sink: &mut Sink<'_>,
    ) -> Result<CellReadInfo> {
        self.read_cell_with(name, range, false, sink)
    }

    fn read_cell_with(
        &self,
        name: &str,
        range: Range<u64>,
        strict_tables: bool,
        sink: &mut Sink<'_>,
    ) -> Result<CellReadInfo> {
        let counters = self.counters();
        counters.cells_read.fetch_add(1, Ordering::Relaxed);
        if let Source::Oasis { features, .. } = self
            && (!features.strict || features.gzip)
        {
            counters
                .non_strict_cell_reads
                .fetch_add(1, Ordering::Relaxed);
        }
        match self {
            Source::Gds { .. } => {
                let bytes = self.gds_stream()?.expect("a GDSII source");
                let mut skipped = SkipCounts::default();
                gds_cell(bytes, name, range, &mut skipped, sink)?;
                Ok(CellReadInfo {
                    skipped,
                    cblock_seen: false,
                })
            }
            Source::Oasis {
                bytes,
                read,
                features,
                tables,
                ..
            } => {
                if features.gzip {
                    return Err(IndexError::Unsupported(
                        "a gzip-wrapped OASIS file cannot be read one cell at a time".to_string(),
                    ));
                }
                let known = match strict_tables.then(|| self.strict_tables()).transpose()? {
                    Some(Some(t)) => Some(t),
                    _ => tables.get(),
                };
                // Without name tables (a file that is not strict, not scanned) the CELL record
                // is entered at the offset the index recorded: an inline name is compared with
                // `name`; a reference number cannot be resolved and is trusted, since the offset
                // came from an index built from this exact source.
                let mut stream = match known {
                    Some(known) => {
                        OasisStream::cell_at_named(bytes, range.start, name, known, read)?
                    }
                    None => OasisStream::cell_at(bytes, range.start, read)?,
                };
                let mut first = known.is_none();
                let mut conv = OasisConverter::default();
                let mut ended = false;
                while let Some(item) = stream.next()? {
                    note_reached(stream.offset());
                    if std::mem::take(&mut first)
                        && let StreamItem::CellStart {
                            cell: CellRef::Name(found),
                            offset,
                        } = &item
                        && found != name
                    {
                        return Err(OasisError::InvalidValue {
                            offset: *offset,
                            what: "cell at offset has another name",
                        }
                        .into());
                    }
                    match item {
                        StreamItem::CellEnd { .. } => {
                            ended = true;
                            conv.item(item, sink)?;
                        }
                        StreamItem::Extension { .. } => conv.skipped.extensions += 1,
                        StreamItem::CellStart { .. }
                        | StreamItem::Element(_)
                        | StreamItem::CellProperty(_) => conv.item(item, sink)?,
                        _ => {
                            return Err(OasisError::InvalidValue {
                                offset: stream.offset(),
                                what: "record inside a cell",
                            }
                            .into());
                        }
                    }
                }
                if !ended {
                    return Err(OasisError::Truncated {
                        offset: stream.offset(),
                    }
                    .into());
                }
                Ok(CellReadInfo {
                    skipped: conv.skipped,
                    cblock_seen: stream.cblock_seen(),
                })
            }
        }
    }
}

// ---------------------------------------------------------------------------------------
// GDSII.
// ---------------------------------------------------------------------------------------

/// The structure `name` at `range`, as events.
fn gds_cell(
    bytes: &[u8],
    name: &str,
    range: Range<u64>,
    skipped: &mut SkipCounts,
    sink: &mut Sink<'_>,
) -> Result<()> {
    let span = StructureSpan {
        name: name.to_string(),
        range: range.clone(),
    };
    let (found, elements) = rectilis_gds::structure_elements(bytes, &span)?;
    if found != name {
        return Err(GdsError::InvalidValue {
            offset: range.start,
            what: "structure has another name",
        }
        .into());
    }
    note_reached(range.start);
    sink(SourceEvent::CellStart {
        name: CellName::Name(found),
        offset: range.start,
    })?;
    gds_elements(elements, skipped, sink)?;
    note_reached(range.end);
    sink(SourceEvent::CellEnd { end: range.end })
}

fn gds_elements(
    elements: ElementIter<'_>,
    skipped: &mut SkipCounts,
    sink: &mut Sink<'_>,
) -> Result<()> {
    use rectilis_gds::Element as G;
    let mut numbering = Numbering::default();
    for element in elements {
        let element = element?;
        let mut list: Vec<RawProperty> = element
            .properties()
            .iter()
            .map(|p| raw_property(rectilis_oasis::gds_property(p)))
            .collect();
        let sink = &mut |e| numbering.deliver(e, std::mem::take(&mut list), sink);
        match element {
            G::Boundary(b) => {
                let key = LayerKey {
                    layer: u64::from(b.layer),
                    datatype: u64::from(b.datatype),
                };
                gds_polygon(key, b.points, skipped, sink)?;
            }
            G::Box(b) => {
                let key = LayerKey {
                    layer: u64::from(b.layer),
                    datatype: u64::from(b.boxtype),
                };
                gds_polygon(key, b.points, skipped, sink)?;
            }
            G::Path(p) => {
                let key = LayerKey {
                    layer: u64::from(p.layer),
                    datatype: u64::from(p.datatype),
                };
                gds_path(key, &p, skipped, sink)?;
            }
            G::Text(t) => sink(SourceEvent::Text(TextRaw {
                key: LayerKey {
                    layer: u64::from(t.layer),
                    datatype: u64::from(t.texttype),
                },
                string: CellName::Name(t.string),
                at: t.origin,
                rep: None,
                properties: None,
            }))?,
            G::Sref(r) => sink(SourceEvent::Instance(InstanceRaw {
                child: CellName::Name(r.sname),
                placement: gds_placement(&r.strans, r.origin),
                rep: None,
                properties: None,
            }))?,
            G::Aref(a) => {
                let rep = Rep::from(&aref_repetition(&a)?);
                sink(SourceEvent::Instance(InstanceRaw {
                    child: CellName::Name(a.sname),
                    placement: gds_placement(&a.strans, a.origin),
                    rep: Some(rep),
                    properties: None,
                }))?;
            }
            G::Node(_) => skipped.nodes += 1,
        }
    }
    Ok(())
}

/// The absolute magnification and angle flags are ignored, as widely used readers ignore them.
/// The GDSII manual defines them as absolute and `rectilis_gds::flatten` honours them, so this path
/// differs from the flattener on purpose.
fn gds_placement(strans: &rectilis_gds::Strans, at: Point) -> Placement {
    Placement {
        at,
        mirror_x: strans.reflect_x,
        angle_deg: strans.angle_deg,
        magnification: strans.mag,
    }
}

fn gds_polygon(
    key: LayerKey,
    mut points: Vec<Point>,
    skipped: &mut SkipCounts,
    sink: &mut Sink<'_>,
) -> Result<()> {
    drop_closing_point(&mut points);
    if !three_distinct(&points) {
        skipped.degenerate_shapes += 1;
        return Ok(());
    }
    let geometry = if points.len() == 4 {
        let polygon = Polygon { points };
        match polygon.as_axis_aligned_rect() {
            Some(rect) => Geometry::Rect(rect),
            None => Geometry::Polygon(polygon.points),
        }
    } else {
        Geometry::Polygon(points)
    };
    sink(SourceEvent::Shape(Shape {
        key,
        geometry,
        rep: None,
        properties: None,
    }))
}

fn gds_path(
    key: LayerKey,
    path: &GdsPath,
    skipped: &mut SkipCounts,
    sink: &mut Sink<'_>,
) -> Result<()> {
    let outline = match rectilis_gds::path_outline(path, ROUND_SEGMENTS) {
        Ok(polygon) => polygon.points,
        Err(GdsError::DegeneratePath(_)) => {
            skipped.degenerate_shapes += 1;
            return Ok(());
        }
        Err(e) => return Err(e.into()),
    };
    polygon_shape(key, outline, None, skipped, sink)
}

// ---------------------------------------------------------------------------------------
// Shared.
// ---------------------------------------------------------------------------------------

fn drop_closing_point(points: &mut Vec<Point>) {
    if points.len() > 1 && points.first() == points.last() {
        points.pop();
    }
}

/// Whether the points include at least three different ones.
fn three_distinct(points: &[Point]) -> bool {
    let mut seen = [Point::new(0, 0); 3];
    let mut n = 0;
    for &p in points {
        if !seen[..n].contains(&p) {
            seen[n] = p;
            n += 1;
            if n == 3 {
                return true;
            }
        }
    }
    false
}

/// A polygon shape, or a count when fewer than three distinct points remain.
fn polygon_shape(
    key: LayerKey,
    mut points: Vec<Point>,
    rep: Option<Rep>,
    skipped: &mut SkipCounts,
    sink: &mut Sink<'_>,
) -> Result<()> {
    drop_closing_point(&mut points);
    if !three_distinct(&points) {
        skipped.degenerate_shapes += 1;
        return Ok(());
    }
    sink(SourceEvent::Shape(Shape {
        key,
        geometry: Geometry::Polygon(points),
        rep,
        properties: None,
    }))
}

// ---------------------------------------------------------------------------------------
// OASIS.
// ---------------------------------------------------------------------------------------

fn cell_name(r: CellRef) -> CellName {
    match r {
        CellRef::Name(s) => CellName::Name(s),
        CellRef::Number(n) => CellName::Number(n),
    }
}

fn name_ref(r: NameRef) -> CellName {
    match r {
        NameRef::Name(s) => CellName::Name(s),
        NameRef::Number(n) => CellName::Number(n),
    }
}

fn rep_of(r: &Option<Repetition>) -> Option<Rep> {
    r.as_ref().map(Rep::from)
}

/// Turns the items of one OASIS cell into events.
#[derive(Default)]
struct OasisConverter {
    skipped: SkipCounts,
    numbering: Numbering,
}

impl OasisConverter {
    fn item(&mut self, item: StreamItem, sink: &mut Sink<'_>) -> Result<()> {
        match item {
            StreamItem::CellStart { cell, offset } => {
                self.numbering = Numbering::default();
                sink(SourceEvent::CellStart {
                    name: cell_name(cell),
                    offset,
                })
            }
            StreamItem::CellEnd { end } => sink(SourceEvent::CellEnd { end }),
            StreamItem::CellProperty(p) => sink(SourceEvent::Properties {
                owner: None,
                list: vec![raw_property(p)],
            }),
            StreamItem::Element(mut e) => {
                let mut list: Vec<RawProperty> = std::mem::take(e.properties_mut())
                    .into_iter()
                    .map(raw_property)
                    .collect();
                let (skipped, numbering) = (&mut self.skipped, &mut self.numbering);
                element_events(e, skipped, &mut |ev| {
                    numbering.deliver(ev, std::mem::take(&mut list), sink)
                })
            }
            // The records around cells are not part of the index.
            _ => Ok(()),
        }
    }
}

/// Numbers the elements of one cell as they are delivered, and attaches their properties: each
/// shape, text and instance takes the next [`PropertyRef`]; one with properties carries it and is
/// followed by a `Properties` event. An element that is skipped takes no number.
#[derive(Default)]
struct Numbering {
    next: u32,
}

impl Numbering {
    fn deliver(
        &mut self,
        mut e: SourceEvent,
        list: Vec<RawProperty>,
        sink: &mut Sink<'_>,
    ) -> Result<()> {
        let r = PropertyRef(self.next);
        self.next = self.next.saturating_add(1);
        if list.is_empty() {
            return sink(e);
        }
        match &mut e {
            SourceEvent::Shape(s) => s.properties = Some(r),
            SourceEvent::Text(t) => t.properties = Some(r),
            SourceEvent::Instance(i) => i.properties = Some(r),
            _ => {}
        }
        sink(e)?;
        sink(SourceEvent::Properties {
            owner: Some(r),
            list,
        })
    }
}

/// What a property costs the name tables' budget while the file's own wait for the build.
fn property_cost(p: &rectilis_oasis::Property) -> u64 {
    128 + 32 * p.values.len() as u64
}

/// A property as OASIS writes it, the inverse of `raw_property`: text an a-string can hold as
/// one, other text and bytes as a b-string, and the standard bit on every name the standard
/// reserves (`S_`).
pub fn oasis_property(p: &IndexProperty) -> rectilis_oasis::Property {
    use rectilis_oasis::PropValue as V;
    let astring = |s: &str| s.bytes().all(|b| (0x20..=0x7e).contains(&b));
    rectilis_oasis::Property {
        name: NameRef::Name(p.name.clone()),
        values: p
            .values
            .iter()
            .map(|v| match v {
                PropertyValue::Real(r) => V::Real(*r),
                PropertyValue::UInt(n) => V::UInt(*n),
                PropertyValue::SInt(n) => V::SInt(*n),
                PropertyValue::String(s) if astring(s) => V::AString(s.clone()),
                PropertyValue::String(s) => V::BString(s.as_bytes().to_vec()),
                PropertyValue::Bytes(b) => V::BString(b.clone()),
            })
            .collect(),
        standard: p.name.starts_with("S_"),
    }
}

fn raw_property(p: rectilis_oasis::Property) -> RawProperty {
    use rectilis_oasis::PropValue as V;
    RawProperty {
        name: match p.name {
            NameRef::Name(s) => RawName::Name(s),
            NameRef::Number(n) => RawName::Number(n),
        },
        values: p
            .values
            .into_iter()
            .map(|v| match v {
                V::Real(r) => RawValue::Value(PropertyValue::Real(r)),
                V::UInt(n) => RawValue::Value(PropertyValue::UInt(n)),
                V::SInt(n) => RawValue::Value(PropertyValue::SInt(n)),
                V::AString(s) | V::NString(s) => RawValue::Value(PropertyValue::String(s)),
                V::BString(b) => RawValue::Value(PropertyValue::Bytes(b)),
                V::AStringRef(number) | V::NStringRef(number) => RawValue::StringRef {
                    number,
                    bytes: false,
                },
                V::BStringRef(number) => RawValue::StringRef {
                    number,
                    bytes: true,
                },
            })
            .collect(),
    }
}

fn property_tables(t: &NameTables) -> PropertyTables {
    PropertyTables {
        names: t.prop_names().map(|(n, s)| (n, s.into_owned())).collect(),
        strings: t.prop_strings().map(|(n, b)| (n, b.to_vec())).collect(),
    }
}

/// One OASIS element as the events it stands for (none, when it is skipped).
fn element_events(e: Element, skipped: &mut SkipCounts, sink: &mut Sink<'_>) -> Result<()> {
    match e {
        Element::Placement(p) => sink(SourceEvent::Instance(InstanceRaw {
            child: name_ref(p.cell),
            placement: Placement {
                at: p.at,
                mirror_x: p.flip,
                angle_deg: p.angle_deg,
                magnification: p.magnification,
            },
            rep: rep_of(&p.repetition),
            properties: None,
        })),
        Element::Text(t) => sink(SourceEvent::Text(TextRaw {
            key: LayerKey {
                layer: t.layer,
                datatype: t.texttype,
            },
            string: name_ref(t.string),
            at: t.at,
            rep: rep_of(&t.repetition),
            properties: None,
        })),
        Element::XGeometry(_) => {
            skipped.xgeometry += 1;
            Ok(())
        }
        Element::Polygon(p) => {
            let key = LayerKey {
                layer: p.layer,
                datatype: p.datatype,
            };
            polygon_shape(key, p.points, rep_of(&p.repetition), skipped, sink)
        }
        Element::Path(p) => {
            let key = LayerKey {
                layer: p.layer,
                datatype: p.datatype,
            };
            let spec = PathSpec {
                points: &p.points,
                half_width: p.half_width as f64,
                bgn_ext: p.start_extension as f64,
                end_ext: p.end_extension as f64,
                round_segments: None,
            };
            match outline_path(&spec) {
                Ok(v) => {
                    let outline = round_points(v.into_iter());
                    polygon_shape(key, outline, rep_of(&p.repetition), skipped, sink)
                }
                // `PathError` has only degenerate cases: no width, no length, or an
                // extension that consumes its segment.
                Err(_) => {
                    skipped.degenerate_shapes += 1;
                    Ok(())
                }
            }
        }
        Element::Rectangle(_)
        | Element::Trapezoid(_)
        | Element::CTrapezoid(_)
        | Element::Circle(_) => {
            let (layer, datatype, rep) = match &e {
                Element::Rectangle(s) => (s.layer, s.datatype, rep_of(&s.repetition)),
                Element::Trapezoid(s) => (s.layer, s.datatype, rep_of(&s.repetition)),
                Element::CTrapezoid(s) => (s.layer, s.datatype, rep_of(&s.repetition)),
                Element::Circle(s) => (s.layer, s.datatype, rep_of(&s.repetition)),
                _ => return Ok(()),
            };
            let key = LayerKey { layer, datatype };
            match outline_of(&e, CIRCLE_SEGMENTS)? {
                Some(Outline::Rect(rect)) => sink(SourceEvent::Shape(Shape {
                    key,
                    geometry: Geometry::Rect(rect),
                    rep,
                    properties: None,
                })),
                Some(Outline::Polygon(points)) => polygon_shape(key, points, rep, skipped, sink),
                Some(Outline::Path { .. }) | None => {
                    skipped.degenerate_shapes += 1;
                    Ok(())
                }
            }
        }
    }
}

/// A gzip file that inflates past the cap, as an error that names the cap and the way out.
pub fn gzip_too_large(e: OasisError) -> IndexError {
    match e {
        OasisError::GzipTooLarge { limit } => IndexError::Unsupported(format!(
            "the gzip-wrapped file inflates to more than {limit} bytes, the most it may be \
             inflated to (an eighth of the memory budget, and a fixed amount plus a multiple of \
             the compressed size); decompress it with gunzip and use the result"
        )),
        other => other.into(),
    }
}

/// Memory held for the name tables, bounded as the model budget of the reader is and by the
/// build's share of its memory budget.
struct Retained {
    used: u64,
    cap: u64,
    /// The share of the build's budget, when it is what `cap` was cut to.
    share: Option<(u64, u64)>,
}

impl Retained {
    fn charge(&mut self, n: u64) -> Result<()> {
        self.used = self.used.saturating_add(n);
        if self.used > self.cap {
            return Err(match self.share {
                Some((share, budget)) if share == self.cap => {
                    tables_past_limit("OASIS name tables", share, budget)
                }
                _ => IndexError::BudgetExceeded {
                    what: "OASIS name tables",
                },
            });
        }
        Ok(())
    }
}

/// Conservative cost of a name entry: the entry, its name held three times (the table, its
/// index and the scan's own list) and its properties.
fn entry_cost(e: &NameEntry) -> u64 {
    let props: u64 = e
        .properties
        .iter()
        .map(|p| 128 + 32 * p.values.len() as u64)
        .sum();
    entry_len_cost(e.bytes.len()) + props
}

/// The same for a name of `len` bytes without properties.
fn entry_len_cost(len: usize) -> u64 {
    256 + 3 * len as u64
}

/// One pass over a file that is not strict. Of the name tables only those the build reads are
/// kept: the cellname and textstring tables, without their properties. The propname, propstring
/// and xname records are not read by anything, so they are skipped (a file that defines them
/// inconsistently is not refused for it).
fn scan_oasis(
    bytes: &[u8],
    read: &ReadOptions,
    (name_cap, budget): (u64, u64),
    sink: &mut Sink<'_>,
) -> Result<(ScanTables, NameTables)> {
    let (mut stream, start) = OasisStream::open(bytes, read).map_err(gzip_too_large)?;
    let whole = read.max_model_bytes.saturating_add(
        read.model_bytes_per_input_byte
            .saturating_mul(bytes.len() as u64),
    );
    let mut retained = Retained {
        used: 0,
        cap: whole.min(name_cap),
        share: Some((name_cap, budget)),
    };
    let mut names = NameTables::new();
    let mut cells: Vec<(String, u64)> = Vec::new();
    let mut layer_names = Vec::new();
    let mut implicit_cells = 0u64;
    let mut conv = OasisConverter::default();
    let mut file_properties = Vec::new();
    while let Some(item) = stream.next()? {
        note_reached(stream.offset());
        match item {
            StreamItem::Name(NameEntry {
                table: NameTable::XName,
                ..
            }) => {}
            StreamItem::FileProperty(p) => {
                retained.charge(property_cost(&p))?;
                file_properties.push(raw_property(p));
            }
            StreamItem::Name(mut entry) => {
                entry.properties.clear();
                retained.charge(entry_cost(&entry))?;
                let number = match (entry.table, entry.number) {
                    (NameTable::CellName, Some(n)) => {
                        let known = names.cell_name(&NameRef::Number(n), entry.offset).is_ok();
                        (!known).then_some(n)
                    }
                    (NameTable::CellName, None) => {
                        implicit_cells += 1;
                        Some(implicit_cells - 1)
                    }
                    _ => None,
                };
                names.add(&entry)?;
                if let Some(n) = number {
                    cells.push((String::from_utf8_lossy(&entry.bytes).into_owned(), n));
                }
            }
            StreamItem::LayerName(l, props) => {
                retained.charge(128 + l.name.len() as u64 + 128 * props.len() as u64)?;
                layer_names.push(l);
            }
            StreamItem::Extension { .. } => conv.skipped.extensions += 1,
            StreamItem::End { .. } => {}
            other => conv.item(other, sink)?,
        }
    }
    let texts = names
        .text_strings()
        .map(|(n, s)| (n, s.to_string()))
        .collect();
    let result = ScanTables {
        cells,
        texts,
        layer_names,
        meters_per_dbu: 1e-6 / start.unit,
        user_units_per_dbu: 1.0 / start.unit,
        cblock_seen: stream.cblock_seen(),
        skipped: conv.skipped,
        name_bytes: retained.used,
        file_properties,
        property_tables: property_tables(&names),
    };
    Ok((result, names))
}
