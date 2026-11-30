// SPDX-License-Identifier: MIT OR Apache-2.0
//! A GDSII or OASIS file streamed into a strict-mode OASIS file.
//!
//! Memory is one element plus one CBLOCK, never a whole cell. GDSII structures stream through
//! `structure_elements`. An OASIS file streams through `OasisStream`; names are resolved through
//! `NameTables`, which a strict input reads first from its table regions (one pass) and a
//! non-strict input collects in a first pass over the file (two passes). Element, cell and file
//! properties and layer names carry over, and CELLNAME properties are given to the writer as
//! their entries are met. A GDSII property becomes the standard `S_GDS_PROPERTY`. Dropped, and
//! counted: XNAME and XELEMENT records, properties of the other name tables and of LAYERNAME, and
//! GDSII NODE elements with their properties ([`Dropped::gds_properties`]).
//!
//! With an index given, each defined cell gets an `S_BOUNDING_BOX` (§15.3) from it, `Empty` when
//! the index has no box. A box the input carried is replaced, and a file property
//! `S_BOUNDING_BOXES_AVAILABLE` of 2 (every cell) is written in place of the input's. The index is
//! built from the input's own geometry, so the boxes are the ones every other surface sees.
//!
//! The output is written to a temporary file and renamed into place, so it replaces a symlinked
//! output with a regular file, takes its permissions from the umask, and on Windows fails if the
//! output is open elsewhere.
//!
//! The name tables are the one thing that grows with the input. They are charged to a quarter of
//! the memory budget (at least 16 MiB), the writer's own copy of the names inside that figure, and
//! the rewrite stops with an error past it. The tables the writer rebuilds from use are not kept
//! beyond what [`NameTables`] needs to resolve references.
//!
//! A gzip-wrapped input is inflated whole by the reader, so one that would inflate to more than
//! `memory_budget / 8` (at least 1 MiB), or whose compressed size is over that, is refused with the
//! message that names `gunzip` (see `IndexOptions::effective_read_for`).
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::Path;

use rectilis_gds::{Element as GdsElement, scan_structures, structure_elements};
use rectilis_oasis::{
    CellRef, Element, FileFeatures, NameEntry, NameRef, NameTable, NameTables, OasisStream,
    OasisStreamWriter, PropValue, Property, ReadOptions, S_BOUNDING_BOX, SBoundingBox, StreamItem,
    StreamWriteOptions, element_from_gds, read_strict_tables, s_bounding_box,
};

use super::writer::{rename_into_place, temp_path, write_err};
use super::{OpError, index_err};
use crate::build::IndexOptions;
use crate::map::Mapped;
use crate::outputs::Kind;
use crate::reader::Index;
use crate::source::Source;

/// What the name tables of an OASIS input may cost: a quarter of the memory budget, at least
/// 16 MiB. The names are held twice, as read and as the writer numbers them, and the tables are
/// counted as the model budget counts them (names twice, entries, properties), so the writer's
/// copy is inside the figure. Past it the rewrite stops with a model-too-large error.
fn table_limit(memory_budget: u64) -> u64 {
    (memory_budget / 4).max(16 << 20)
}

/// Segments per full circle for round path ends, as the index builder uses.
const ROUND_SEGMENTS: u32 = 64;

/// How much input is read between releases of the pages already consumed.
const RELEASE_STEP: usize = 16 << 20;

/// What a rewrite could not carry, counted.
#[derive(Clone, Copy, Debug, Default)]
pub struct Dropped {
    /// XNAME and XELEMENT records.
    pub extensions: u64,
    /// Properties of name tables other than CELLNAME, and of LAYERNAME.
    pub name_table_properties: u64,
    /// GDSII NODE elements.
    pub nodes: u64,
    /// The properties of those NODE elements.
    pub gds_properties: u64,
}

/// What a rewrite wrote.
#[derive(Clone, Copy, Debug)]
pub struct RewriteReport {
    /// Cells written.
    pub cells: u64,
    /// The size of the input.
    pub bytes_in: u64,
    /// The size of the output.
    pub bytes_out: u64,
    /// The input was strict-mode OASIS already.
    pub was_strict: bool,
    /// The input arrived gzip-wrapped.
    pub was_gzip: bool,
    /// What could not be carried.
    pub dropped: Dropped,
}

/// How to rewrite.
#[derive(Clone, Copy, Debug)]
pub struct RewriteOptions {
    /// Compress cells into CBLOCKs.
    pub cblocks: bool,
    /// Let the output replace a layout already at its path.
    pub overwrite: bool,
}

/// Streams `file` into strict-mode OASIS at `out`. `boxes` is called once the input is open and
/// known to be readable, and gives the index whose boxes become `S_BOUNDING_BOX`, or `None` for
/// an output without them; it is a call so that an input that cannot be read fails before an
/// index is built for it.
pub fn rewrite_strict(
    file: &Path,
    out: &Path,
    index_options: &IndexOptions,
    options: RewriteOptions,
    boxes: impl FnOnce() -> Result<Option<Index>, OpError>,
) -> Result<RewriteReport, OpError> {
    let mapped = Mapped::open(file).map_err(|e| OpError::io(format!("{}: {e}", file.display())))?;
    mapped.advise_sequential();
    let bytes = mapped.bytes();
    let read = index_options.effective_read_for(bytes);
    let at_file = index_err(file);
    let source = Source::open(bytes, &read).map_err(&at_file)?;
    source
        .check_inflatable(index_options.memory_budget)
        .map_err(&at_file)?;
    let index = boxes()?;
    let boxes = index.as_ref().map(Boxes);

    let tmp = temp_path(out);
    let sink = File::options()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .map_err(|e| {
            OpError::io(format!(
                "{}: cannot create {}: {e}",
                out.display(),
                tmp.display()
            ))
        })?;
    let sink = BufWriter::with_capacity(1 << 20, sink);
    let write = StreamWriteOptions {
        cblocks: options.cblocks,
        ..StreamWriteOptions::default()
    };
    let result = match &source {
        Source::Gds { .. } => {
            let stream = source
                .gds_stream()
                .map_err(&at_file)?
                .expect("a GDSII source");
            // The pages of a gzip wrapper were all read by the inflate; there is nothing to release.
            let mapped = (!source.is_gzip()).then_some(&mapped);
            rewrite_gds(stream, mapped, sink, write, boxes.as_ref())
        }
        Source::Oasis { features, .. } => {
            let tables = table_limit(index_options.memory_budget);
            // Names, and what the stream keeps for XNAME, are charged to the limit and not to the
            // size of the input.
            let read = ReadOptions {
                max_model_bytes: tables,
                model_bytes_per_input_byte: 0,
                ..read
            };
            rewrite_oasis(
                &mapped,
                features,
                &read,
                tables,
                sink,
                write,
                boxes.as_ref(),
            )
        }
    };
    let (cells, dropped) = match result {
        Ok(done) => done,
        Err(e) => {
            let _ = fs::remove_file(&tmp);
            return Err(e);
        }
    };
    // The rename replaces the directory entry only, never an inode the input is mapped from.
    rename_into_place(&tmp, out, Kind::Layout, options.overwrite)?;
    let bytes_out = fs::metadata(out)
        .map_err(|e| OpError::io(format!("{}: {e}", out.display())))?
        .len();
    Ok(RewriteReport {
        cells,
        bytes_in: bytes.len() as u64,
        bytes_out,
        was_strict: matches!(&source, Source::Oasis { features, .. } if features.strict),
        was_gzip: source.is_gzip(),
        dropped,
    })
}
/// The boxes of the input's index, as `S_BOUNDING_BOX` properties.
struct Boxes<'a>(&'a Index);

impl Boxes<'_> {
    /// The property for the defined cell `name`; `None` for a name the index has as a ghost.
    fn property(&self, name: &str) -> Result<Option<Property>, OpError> {
        let Some(id) = self.0.cell_by_name(name) else {
            return Ok(None);
        };
        let info = self.0.cell(id)?;
        if info.ghost {
            return Ok(None);
        }
        Ok(Some(s_bounding_box(
            &info.bbox.map_or(SBoundingBox::Empty, SBoundingBox::Known),
        )))
    }
}

/// Every cell has a box (§15.3: 2 is all cells).
fn boxes_available() -> Property {
    Property {
        name: NameRef::Name("S_BOUNDING_BOXES_AVAILABLE".to_string()),
        values: vec![PropValue::UInt(2)],
        standard: true,
    }
}

fn is_named(p: &Property, wanted: &str) -> bool {
    matches!(&p.name, NameRef::Name(n) if n == wanted)
}

fn finish<W: Write>(writer: OasisStreamWriter<W>) -> Result<(), OpError> {
    let mut sink = writer.finish().map_err(write_err)?;
    sink.flush().map_err(write_err)
}

/// The OASIS unit (grid steps per micron) for a GDSII database unit, snapped to an integer when
/// it is within rounding error of one.
fn unit_for(meters_per_dbu: f64) -> f64 {
    let unit = 1e-6 / meters_per_dbu;
    let nearest = unit.round();
    if nearest >= 1.0 && (unit - nearest).abs() <= nearest * 1e-9 {
        nearest
    } else {
        unit
    }
}

fn rewrite_gds<W: Write>(
    bytes: &[u8],
    mapped: Option<&Mapped>,
    sink: W,
    write: StreamWriteOptions,
    boxes: Option<&Boxes<'_>>,
) -> Result<(u64, Dropped), OpError> {
    let (header, spans) = scan_structures(bytes)?;
    let mut writer = OasisStreamWriter::new(sink, "1.0", unit_for(header.meters_per_dbu), write)
        .map_err(write_err)?;
    if boxes.is_some() {
        writer
            .file_property(&boxes_available())
            .map_err(write_err)?;
    }
    let mut dropped = Dropped::default();
    let mut released = 0usize;
    for span in &spans {
        if let Some(mapped) = mapped {
            release_behind(mapped, span.range.start, &mut released);
        }
        let (name, elements) = structure_elements(bytes, span)?;
        writer.begin_cell(&name, &[]).map_err(|e| {
            if e.kind() == std::io::ErrorKind::InvalidInput {
                OpError::input(format!("cell {name:?} cannot be written as OASIS: {e}"))
            } else {
                write_err(e)
            }
        })?;
        if let Some(prop) = boxes.map(|b| b.property(&name)).transpose()?.flatten() {
            writer
                .cell_name_properties(&name, &[prop])
                .map_err(write_err)?;
        }
        for element in elements {
            let element = element?;
            if matches!(element, GdsElement::Node(_)) {
                dropped.nodes += 1;
                dropped.gds_properties += element.properties().len() as u64;
                continue;
            }
            if let Some(converted) = element_from_gds(&element, ROUND_SEGMENTS)? {
                writer.element(&converted).map_err(write_err)?;
            }
        }
        writer.end_cell().map_err(write_err)?;
    }
    finish(writer)?;
    Ok((spans.len() as u64, dropped))
}

fn utf8(bytes: &[u8], at: u64) -> Result<String, OpError> {
    String::from_utf8(bytes.to_vec())
        .map_err(|_| OpError::input(format!("name at offset {at} is not valid UTF-8")))
}

fn resolve_element(el: &mut Element, tables: &NameTables, at: u64) -> Result<(), OpError> {
    match el {
        Element::Placement(p) if matches!(p.cell, NameRef::Number(_)) => {
            p.cell = NameRef::Name(tables.cell_name(&p.cell, at)?);
        }
        Element::Text(t) if matches!(t.string, NameRef::Number(_)) => {
            t.string = NameRef::Name(tables.text_string(&t.string, at)?);
        }
        _ => {}
    }
    for p in el.properties_mut() {
        *p = tables.resolve_property(p, at)?;
    }
    Ok(())
}

fn resolve_all(props: &[Property], tables: &NameTables, at: u64) -> Result<Vec<Property>, OpError> {
    props
        .iter()
        .map(|p| tables.resolve_property(p, at).map_err(OpError::from))
        .collect()
}

/// The name tables of a non-strict file, collected in a pass that decodes and drops everything
/// else.
fn collect_tables(mapped: &Mapped, read: &ReadOptions, limit: u64) -> Result<NameTables, OpError> {
    let (mut stream, start) = OasisStream::open(mapped.bytes(), read)
        .map_err(|e| OpError::from(crate::source::gzip_too_large(e)))?;
    let mut tables = NameTables::new();
    let mut released = 0usize;
    while let Some(item) = stream.next()? {
        if !start.was_gzipped {
            release_behind(mapped, stream.offset(), &mut released);
        }
        if let StreamItem::Name(entry) = item {
            tables.add_within(&entry, limit)?;
        }
    }
    Ok(tables)
}

/// Releases the mapped pages more than [`RELEASE_STEP`] behind `at`, in steps of that size.
fn release_behind(mapped: &Mapped, at: u64, released: &mut usize) {
    let at = usize::try_from(at).unwrap_or(usize::MAX);
    if at >= *released + 2 * RELEASE_STEP {
        let upto = at - RELEASE_STEP;
        mapped.release(*released..upto);
        *released = upto;
    }
}

fn rewrite_oasis<W: Write>(
    mapped: &Mapped,
    features: &FileFeatures,
    read: &ReadOptions,
    table_limit: u64,
    sink: W,
    write: StreamWriteOptions,
    boxes: Option<&Boxes<'_>>,
) -> Result<(u64, Dropped), OpError> {
    let bytes = mapped.bytes();
    let tables = if features.strict && !features.gzip {
        read_strict_tables(bytes, features, read)?
    } else {
        collect_tables(mapped, read, table_limit)?
    };
    let (mut stream, start) = OasisStream::open(bytes, read)
        .map_err(|e| OpError::from(crate::source::gzip_too_large(e)))?;
    let mut writer = OasisStreamWriter::new(sink, "1.0", start.unit, write).map_err(write_err)?;
    if boxes.is_some() {
        writer
            .file_property(&boxes_available())
            .map_err(write_err)?;
    }
    let mut dropped = Dropped::default();
    let mut cells = 0u64;
    // Cells whose CELLNAME properties were already given (with their box), so that a cell met
    // before its table entry gets its box once and the entry then adds the input's own properties.
    let mut named: HashSet<String> = HashSet::new();
    // True from a CELL record until the next item that is not one of its properties.
    let mut cell_head = false;
    let mut released = 0usize;
    while let Some(item) = stream.next()? {
        let at = stream.offset();
        if !start.was_gzipped {
            release_behind(mapped, at, &mut released);
        }
        if let StreamItem::CellProperty(p) = item {
            if !cell_head {
                return Err(OpError::input(format!(
                    "property outside a cell at offset {at}"
                )));
            }
            // Written as it arrives, so a run of repeat-property records costs no memory.
            let p = tables.resolve_property(&p, at)?;
            writer.cell_property(&p).map_err(write_err)?;
            continue;
        }
        cell_head = matches!(item, StreamItem::CellStart { .. });
        match item {
            StreamItem::CellStart { cell, offset } => {
                let name = match cell {
                    CellRef::Name(n) => n,
                    CellRef::Number(n) => tables.cell_name(&NameRef::Number(n), offset)?,
                };
                cells += 1;
                writer.begin_cell(&name, &[]).map_err(write_err)?;
                if let Some(b) = boxes
                    && !named.contains(&name)
                    && let Some(prop) = b.property(&name)?
                {
                    writer
                        .cell_name_properties(&name, &[prop])
                        .map_err(write_err)?;
                }
            }
            StreamItem::Element(mut el) => {
                resolve_element(&mut el, &tables, at)?;
                writer.element(&el).map_err(write_err)?;
            }
            StreamItem::CellProperty(_) => unreachable!("handled above"),
            StreamItem::CellEnd { .. } => writer.end_cell().map_err(write_err)?,
            StreamItem::Name(entry) => name_entry(
                &entry,
                &tables,
                &mut writer,
                &mut dropped,
                boxes,
                &mut named,
            )?,
            StreamItem::LayerName(layer, props) => {
                dropped.name_table_properties += props.len() as u64;
                writer.layer_name(&layer).map_err(write_err)?;
            }
            StreamItem::FileProperty(p) => {
                let p = tables.resolve_property(&p, at)?;
                if boxes.is_some() && is_named(&p, "S_BOUNDING_BOXES_AVAILABLE") {
                    continue;
                }
                writer.file_property(&p).map_err(write_err)?;
            }
            StreamItem::Extension { .. } => dropped.extensions += 1,
            StreamItem::End { .. } => break,
        }
    }
    finish(writer)?;
    Ok((cells, dropped))
}

/// CELLNAME properties go to the writer; the other tables are rebuilt from use, so their
/// properties are dropped and counted. With boxes, a defined cell's entry also carries its box in
/// place of any the input had.
fn name_entry<W: Write>(
    entry: &NameEntry,
    tables: &NameTables,
    writer: &mut OasisStreamWriter<W>,
    dropped: &mut Dropped,
    boxes: Option<&Boxes<'_>>,
    named: &mut HashSet<String>,
) -> Result<(), OpError> {
    if entry.table != NameTable::CellName {
        dropped.name_table_properties += entry.properties.len() as u64;
        return Ok(());
    }
    let name = utf8(&entry.bytes, entry.offset)?;
    let mut props = resolve_all(&entry.properties, tables, entry.offset)?;
    if let Some(b) = boxes {
        let Some(own) = b.property(&name)? else {
            // A name the index has only as a ghost: its properties go as they are.
            if props.is_empty() {
                return Ok(());
            }
            return writer
                .cell_name_properties(&name, &props)
                .map_err(write_err);
        };
        props.retain(|p| !is_named(p, S_BOUNDING_BOX));
        props.push(own);
        named.insert(name.clone());
    } else if props.is_empty() {
        return Ok(());
    }
    writer
        .cell_name_properties(&name, &props)
        .map_err(write_err)
}
