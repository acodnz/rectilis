// SPDX-License-Identifier: MIT OR Apache-2.0
use crate::record::RecordType;

/// Errors from reading or flattening a GDSII stream.
///
/// Every `offset` is a byte offset into the input given to the reading function; for
/// [`crate::parse_structure`] it is an offset into the whole file, not into the span. Each
/// variant says which byte it points at. The writer does not use this type: it reports I/O
/// failures and unwritable values as [`std::io::Error`].
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum GdsError {
    /// A record header or payload runs past the end of the input. `offset` is the start of that
    /// record.
    #[error("truncated record at offset {offset}")]
    Truncated {
        /// Where the truncated record starts.
        offset: u64,
    },
    /// A record length is below 4 or odd. `offset` is the start of that record.
    #[error("bad record length {length} at offset {offset}")]
    BadRecordLength {
        /// Where that record starts.
        offset: u64,
        /// The length the record claims.
        length: u16,
    },
    /// A record has an unknown data type code, or not the data type its reader expects.
    /// `offset` is the start of that record.
    #[error("unexpected data type {found} for {record:?} at offset {offset}")]
    BadDataType {
        /// Where that record starts.
        offset: u64,
        /// The record whose data type is wrong.
        record: RecordType,
        /// The data type code the record carries.
        found: u8,
    },
    /// A record appears where it is not allowed. `offset` is the start of that record.
    #[error("unexpected {record:?} at offset {offset}: {context}")]
    Unexpected {
        /// Where that record starts.
        offset: u64,
        /// The record that is not allowed there.
        record: RecordType,
        /// What the reader was reading when it appeared.
        context: &'static str,
    },
    /// A required record is missing. For a library-level record (HEADER, BGNLIB, LIBNAME,
    /// UNITS, ENDLIB) `offset` is the length of the input. For STRNAME it is the structure's
    /// BGNSTR record and for ENDSTR the structure's STRNAME record. For a record an element
    /// needs (ENDEL, LAYER, XY, SNAME and so on) it is the record that opens the element.
    #[error("missing {expected:?} record at offset {offset}")]
    MissingRecord {
        /// Where the reader was when it gave up.
        offset: u64,
        /// The record that should have been there.
        expected: RecordType,
    },
    /// An SREF, AREF or the requested top names a structure the library does not define. No
    /// offset: this comes from flattening.
    #[error("reference to unknown structure {0:?}")]
    UnknownStructure(String),
    /// A structure is entered again on its own reference chain. No offset.
    #[error("reference cycle through structure {0:?}")]
    CycleDetected(String),
    /// References nest deeper than [`crate::FlattenOptions::max_depth`]. No offset.
    #[error("hierarchy deeper than the limit of {limit}")]
    DepthExceeded {
        /// The depth limit that was reached.
        limit: u32,
    },
    /// Flattening would emit more than [`crate::FlattenOptions::max_shapes`] polygons and
    /// texts. No offset.
    #[error("flattened layout would hold more than the limit of {limit} shapes")]
    TooManyShapes {
        /// The shape limit that would have been passed.
        limit: u64,
    },
    /// Flattening would emit more than [`crate::FlattenOptions::max_points`] polygon vertices.
    /// No offset.
    #[error("flattened layout would hold more than the limit of {limit} vertices")]
    TooManyPoints {
        /// The vertex limit that would have been passed.
        limit: u64,
    },
    /// Flattening would visit more than [`crate::FlattenOptions::max_instances`] instances.
    /// No offset.
    #[error("flattening would visit more than the limit of {limit} instances")]
    TooManyInstances {
        /// The instance limit that would have been passed.
        limit: u64,
    },
    /// [`crate::path_outline`] cannot outline the path. No offset.
    #[error("degenerate path: {0}")]
    DegeneratePath(&'static str),
    /// A value is out of range or the wrong size. `offset` is the start of the record holding
    /// it, except for checks on a whole element (point counts of SREF, AREF and TEXT, AREF
    /// column and row counts), where it is the element's ENDEL record, and for a
    /// [`crate::StructureSpan`] outside the input, where it is the span's start.
    #[error("invalid value at offset {offset}: {what}")]
    InvalidValue {
        /// Where the value is.
        offset: u64,
        /// What is wrong with it.
        what: &'static str,
    },
}

impl GdsError {
    /// The limit this failure passed, by a stable name and the value it had, or `None` when the
    /// input is malformed instead. Answered here, where the match need not end in `_`, so that a
    /// variant cannot be added without being called one or the other.
    pub fn limit(&self) -> Option<(&'static str, u64)> {
        match self {
            GdsError::DepthExceeded { limit } => Some(("depth", u64::from(*limit))),
            GdsError::TooManyShapes { limit } => Some(("shapes", *limit)),
            GdsError::TooManyPoints { limit } => Some(("vertices", *limit)),
            GdsError::TooManyInstances { limit } => Some(("instances", *limit)),
            GdsError::Truncated { .. }
            | GdsError::BadRecordLength { .. }
            | GdsError::BadDataType { .. }
            | GdsError::Unexpected { .. }
            | GdsError::MissingRecord { .. }
            | GdsError::UnknownStructure(_)
            | GdsError::CycleDetected(_)
            | GdsError::DegeneratePath(_)
            | GdsError::InvalidValue { .. } => None,
        }
    }
}
