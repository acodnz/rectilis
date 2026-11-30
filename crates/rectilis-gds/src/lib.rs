// SPDX-License-Identifier: MIT OR Apache-2.0
//! GDSII stream reader and writer: the real-number codec, the record lexer, the owned model,
//! the parser, a structure scanner that records byte ranges without decoding elements, a
//! deterministic writer, and a flattener for oracle checks and small files.
//!
//! Every public item carries its own documentation, which the crate root denies going
//! without: the generated reference is the only reference this library has.
#![deny(missing_docs)]

#[cfg(feature = "json")]
mod dump;
mod error;
mod flatten;
mod model;
mod parse;
mod path;
mod real8;
mod record;
mod scan;
mod writer;

#[cfg(feature = "json")]
pub use dump::flat_to_json;
pub use error::GdsError;
pub use flatten::{FlatLayout, FlatText, FlattenOptions, flatten, top_structures};
pub use model::{
    Aref, Boundary, Element, GdsBox, Library, Node, Path, PathType, Property, Sref, Strans,
    Structure, Text,
};
pub use parse::{ElementIter, parse_library};
pub use path::{MAX_ROUND_SEGMENTS, path_outline};
pub use real8::{decode_real8, encode_real8};
pub use record::{DataType, Record, RecordIter, RecordType, records};
pub use scan::{
    LibraryHeader, StructureSpan, parse_structure, scan_structures, scan_structures_with,
    structure_elements,
};
pub use writer::{GdsWriter, write_library};
