// SPDX-License-Identifier: MIT OR Apache-2.0
//! Structure scanner: records each structure's byte range without decoding its elements.

use std::ops::Range;

use crate::error::GdsError;
use crate::model::Structure;
use crate::parse::{ElementIter, parse_structure_records, skip_structure_records, walk_library};
use crate::record::{Record, RecordIter, RecordType, records};

/// Library-level facts read by [`scan_structures`].
#[derive(Debug, Clone, PartialEq)]
pub struct LibraryHeader {
    /// The library's name, from its LIBNAME record.
    pub name: String,
    /// User units per database unit: what a coordinate means to the tool that wrote it.
    pub user_units_per_dbu: f64,
    /// Metres per database unit: the physical size of one coordinate step.
    pub meters_per_dbu: f64,
}

/// A structure's name and byte range: from its BGNSTR record to the byte after its ENDSTR.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StructureSpan {
    /// The structure's name, from its STRNAME record.
    pub name: String,
    /// Where the structure is in the file: its BGNSTR record to the byte past its ENDSTR.
    pub range: Range<u64>,
}

/// Scans a library in one sequential pass, reading record headers and STRNAME payloads only.
/// Like [`crate::parse_library`], it stops at ENDLIB and ignores trailing bytes.
pub fn scan_structures(bytes: &[u8]) -> Result<(LibraryHeader, Vec<StructureSpan>), GdsError> {
    let mut spans = Vec::new();
    let (name, user_units_per_dbu, meters_per_dbu) = walk_library(bytes, |iter, first| {
        let start = first.offset;
        let (name, end) = skip_structure_records(iter, first)?;
        spans.push(StructureSpan {
            name,
            range: start..end,
        });
        Ok(())
    })?;
    let header = LibraryHeader {
        name,
        user_units_per_dbu,
        meters_per_dbu,
    };
    Ok((header, spans))
}

/// As [`scan_structures`], handing each span to `visit` as it is found instead of collecting them:
/// memory stays what `visit` keeps. An `Err` from `visit` stops the scan and is returned.
pub fn scan_structures_with(
    bytes: &[u8],
    mut visit: impl FnMut(StructureSpan) -> Result<(), GdsError>,
) -> Result<LibraryHeader, GdsError> {
    let (name, user_units_per_dbu, meters_per_dbu) = walk_library(bytes, |iter, first| {
        let start = first.offset;
        let (name, end) = skip_structure_records(iter, first)?;
        visit(StructureSpan {
            name,
            range: start..end,
        })
    })?;
    Ok(LibraryHeader {
        name,
        user_units_per_dbu,
        meters_per_dbu,
    })
}

/// Takes the BGNSTR record off the front of the span's bytes. Returns the span's records, with
/// offsets relative to the span, and that first record. Errors carry whole-file offsets.
fn open_span<'a>(
    bytes: &'a [u8],
    span: &StructureSpan,
) -> Result<(RecordIter<'a>, Record<'a>), GdsError> {
    let bad_span = |offset: u64, what: &'static str| GdsError::InvalidValue { offset, what };
    let (start, end) = (span.range.start, span.range.end);
    if start > end || end > bytes.len() as u64 {
        return Err(bad_span(start, "structure span lies outside the input"));
    }
    // Both bounds fit in usize because end <= bytes.len().
    let slice = &bytes[start as usize..end as usize];
    let mut iter = records(slice);
    let shift = |e: GdsError| shift_offset(e, start);
    let first = match iter.next() {
        Some(r) => r.map_err(shift)?,
        None => return Err(bad_span(start, "structure span is empty")),
    };
    if first.rtype != RecordType::BgnStr {
        return Err(shift(GdsError::Unexpected {
            offset: first.offset,
            record: first.rtype,
            context: "structure span must start with BGNSTR",
        }));
    }
    Ok((iter, first))
}

/// Parses the structure at `span` from the whole file's `bytes`. Error offsets are absolute
/// file offsets.
pub fn parse_structure(bytes: &[u8], span: &StructureSpan) -> Result<Structure, GdsError> {
    let (mut iter, first) = open_span(bytes, span)?;
    parse_structure_records(&mut iter, first).map_err(|e| shift_offset(e, span.range.start))
}

/// Opens the structure at `span` for element streaming: returns its name and an iterator over
/// its elements in file order. Error offsets are absolute file offsets, as for
/// [`parse_structure`].
pub fn structure_elements<'a>(
    bytes: &'a [u8],
    span: &StructureSpan,
) -> Result<(String, ElementIter<'a>), GdsError> {
    let (iter, first) = open_span(bytes, span)?;
    ElementIter::start(iter, &first, span.range.start)
        .map_err(|e| shift_offset(e, span.range.start))
}

/// Rebases an error's slice-relative offset onto the whole file.
pub(crate) fn shift_offset(mut e: GdsError, base: u64) -> GdsError {
    match &mut e {
        GdsError::Truncated { offset }
        | GdsError::BadRecordLength { offset, .. }
        | GdsError::BadDataType { offset, .. }
        | GdsError::Unexpected { offset, .. }
        | GdsError::MissingRecord { offset, .. }
        | GdsError::InvalidValue { offset, .. } => *offset += base,
        GdsError::UnknownStructure(_)
        | GdsError::CycleDetected(_)
        | GdsError::DepthExceeded { .. }
        | GdsError::TooManyShapes { .. }
        | GdsError::TooManyInstances { .. }
        | GdsError::TooManyPoints { .. }
        | GdsError::DegeneratePath(_) => {}
    }
    e
}
