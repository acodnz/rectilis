// SPDX-License-Identifier: MIT OR Apache-2.0
//! OASIS stream reader. This module set starts with the error type and the primitive decoders
//! of the OASIS draft (§7): integers, reals, strings and deltas, repetitions, point lists and
//! property values, then records (§11 to §35) and element records with their modal state (§10).
//!
//! Memory bounds, for `parse_oasis` on a slice of `raw_len` bytes: the charged part of the
//! parsed model (elements, properties, names, point lists, repetitions and resolved copies, at
//! their in-memory size) is at most `max_model_bytes + model_bytes_per_input_byte * raw_len`.
//! The peak is about twice that, because `finish` holds the raw element vectors and the resolved
//! elements at the same time, and vector growth slack is not charged. The bounded clones made in
//! `finish` (name properties and the seen sets), table bookkeeping and the gzip buffer are not
//! charged either; each is O(raw_len). The data inflated from gzip and CBLOCKs is capped at
//! `min(max_inflated_bytes, inflate_base + max_inflation_ratio * raw_len)` (see `ReadOptions`).
//! Memory is therefore O(raw_len) plus the fixed bases, not what a small file inflates to.
//!
//! A CBLOCK is inflated through a window, not whole: the window holds at most
//! `ReadOptions::max_record_bytes` of the inflated bytes (the largest record inside a CBLOCK),
//! so the reader's working memory for a CBLOCK does not depend on how large the CBLOCK declares
//! itself. The declared size is still checked against the inflation cap before any inflation.
//!
//! Decision notes:
//!
//! * END validation signature (§14.4.2, §14.5.1): the reader accepts a signature computed over
//!   either extent, from the START record id (what the draft text names) or from the first byte
//!   of the file including the magic bytes (what gdstk and the draft's sample program use). The
//!   cost is that a corrupted file gets two chances to match, so a false accept is about twice
//!   as likely (2 in 2^32 for CRC-32; for CHECKSUM32 the base rate differs but the doubling
//!   holds), and a signature taken over the whole file never distinguishes the two extents. Corruption of the magic bytes themselves is still caught,
//!   because they are compared exactly (`BadMagic`). The writer always signs from START.
//! * A gzip wrapper may have several members, which are read as one stream. Zero bytes after the
//!   last member are tolerated as padding (as `gzip -d` does); any other trailing bytes are an
//!   error, so data is never silently dropped.
//! * The element types `Body`, `Record`, `CellRef` and `Interval` are reachable only through
//!   `RecordReader`, so they are `#[doc(hidden)]` like it.
//!
//! Every public item carries its own documentation, which the crate root denies going
//! without: the generated reference is the only reference this library has.
#![deny(missing_docs)]

mod convert;
mod cursor;
mod elements;
mod error;
mod from_gds;
mod library;
mod modal;
mod model;
mod names;
mod outline;
mod pointlist;
mod property;
mod records;
mod repetition;
mod stream;
mod stream_writer;
mod validity;
mod writer;

pub use convert::{ConvertOptions, to_gds_library};
pub use cursor::Cursor;
pub use elements::{read_element, read_property};
pub use error::{OasisError, Result};
pub use from_gds::{
    S_GDS_PROPERTY, aref_repetition, cell_from_gds, element_from_gds, gds_property,
};
pub use library::{Cell, LayerName, OasisLibrary, TableProperties, parse_oasis};
pub use modal::ModalState;
pub use model::{
    CTrapezoid, Circle, Element, NameRef, Path, Placement, Polygon, Property, Rectangle, Text,
    Trapezoid, XGeometry,
};
pub use names::{NameEntry, NameTable, NameTables};
pub use outline::{Outline, outline_of};
pub use pointlist::read_point_list;
pub use property::{
    PropValue, S_BOUNDING_BOX, SBoundingBox, parse_s_bounding_box, read_prop_value, s_bounding_box,
};
pub use records::{
    Body, CellRef, Interval, PropNameField, PropertyBody, ReadOptions, Record, RecordReader,
    StartInfo, TableOffsets, inflate, read_start,
};
pub use repetition::{Repetition, RepetitionField, read_repetition};
pub use stream::{FileFeatures, OasisStream, StreamItem, probe, read_strict_tables};
pub use stream_writer::{OasisStreamWriter, StreamWriteOptions};
pub use writer::{NameMode, Validation, WriteOptions, write_oasis};
