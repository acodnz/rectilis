// SPDX-License-Identifier: MIT OR Apache-2.0
//! The persisted index: model types, codecs, a packed R-tree and the on-disk record layouts.
//!
//! An index file is a header, a section table and sections of fixed-layout little-endian records
//! (`format`), compressed instance blocks (`iblocks`) and compressed shape tiles (`tiles`), with a
//! packed R-tree (`rtree`) over each cell's instances. A published index is never written to; it
//! is only replaced by `rename`, which is what lets `map` view it in place. Index files are
//! untrusted input: every offset, length and count is checked before use and a bad one is
//! `IndexError::Corrupt`, never a panic or an unbounded allocation.
//!
//! Above the single instance the file holds three more things, so that a view of a layout much
//! bigger than its pixels does work bounded by the pixels: each cell's child counts (`children`),
//! a summary of the placements and area under every R-tree node (`format::NodeSummaryRecord`) and,
//! per tile part and layer, a coarse coverage grid and, for dense parts, a fine one (`coverage`). A
//! query with a feature size and [`query::QueryOptions::with_lod`] uses them to report an R-tree
//! node, a small cell or a tile as one box or a few densities without reading what is below; a
//! cell a few pixels across is reported from a raster of the cell built by a query of its own
//! (`cellraster`), and a dense tile from its fine grids, as [`query::CoverageGrid`]s.
//! `totals::expanded_totals` expands the whole hierarchy from the child counts alone.
//!
//! `build` writes an index from a source in one bounded pass (`open_or_build` also decides
//! whether an existing one can be used), and `source` presents GDSII and OASIS to it as one
//! stream of cell events.
//!
//! # Querying
//!
//! `open_or_build` returns an [`Index`] over a layout, building the sidecar first when it is
//! missing or stale. A [`query::Query`] names a top cell, an optional region, layers, depth,
//! level of detail and a result form; [`Index::query`] delivers the answer to a sink as
//! [`query::QueryEvent`]s (polygons per layer, texts, cell boxes, densities, coverage grids or
//! instances) and
//! stops early when the sink returns `Control::Stop`. [`Index::query_with`] adds a
//! [`query::QueryContext`]: a [`qcache::QueryCache`] shared between queries of one index, and a
//! [`model::CancelFlag`] that ends the query early from another thread. [`Index::cell_content_stream`] reads one
//! cell as stored, a tile or instance block at a time. A query holds at most one tile or block
//! and a bounded cache of small cells, whatever the size of the layout. [`Index::pick`] answers
//! what is under a point: the shapes and placements there, each with its layer, its outline and
//! the placements from the top down to the cell that holds it (see [`pick`]).
//!
//! ```no_run
//! use std::path::Path;
//!
//! use rectilis_geom::{Point, Rect};
//! use rectilis_index::model::Control;
//! use rectilis_index::query::{Query, QueryEvent, QueryOptions};
//! use rectilis_index::{IndexOptions, open_or_build};
//!
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let (index, _report) =
//!     open_or_build(Path::new("chip.gds"), None, &IndexOptions::default(), &mut |_| {})?;
//! let top = index.top_cells()[0];
//! let mut query = Query::flat(top);
//! query.region = Some(Rect { min: Point::new(0, 0), max: Point::new(10_000, 10_000) });
//! let mut polygons = 0;
//! index.query(&query, &QueryOptions::default(), &mut |event: QueryEvent| {
//!     if let QueryEvent::Shapes(batch) = event {
//!         polygons += batch.starts.len().saturating_sub(1);
//!     }
//!     Control::Continue
//! })?;
//! # Ok(())
//! # }
//! ```
//!
//! # Format version
//!
//! `format::FORMAT_VERSION` must be bumped with any change to the layout of the file; an index
//! of another version is rebuilt, never read.
//!
//! Every public item carries its own documentation, which the crate root denies going
//! without: the generated reference is the only reference this library has.
#![deny(missing_docs)]
#![deny(unsafe_code)]

pub mod blocks;
pub mod build;
pub mod cellraster;
pub mod children;
pub mod chunks;
pub mod coverage;
pub mod diff;
mod disk;
/// What can go wrong, as one error type.
pub mod error;
pub mod findings;
pub mod fingerprint;
pub mod format;
/// The hash the index takes over parts of its source, to catch a change that kept the
/// length and the modification time.
pub mod hash;
pub mod iblocks;
#[cfg(feature = "json")]
mod jsonl;
pub mod layer_map;
pub mod layers;
#[cfg(feature = "json")]
pub mod layout_ops;
pub mod locate;
pub mod map;
pub mod model;
pub mod observe;
#[cfg(feature = "json")]
pub mod outputs;
pub mod pick;
pub mod placements;
pub mod properties;
pub mod prune;
pub mod qcache;
pub mod query;
pub mod reader;
#[cfg(feature = "results")]
pub mod results;
pub mod rtree;
pub mod sizing;
pub mod skeleton;
pub mod source;
mod sparse;
pub mod store;
pub mod style;
pub mod tiles;
pub mod totals;
pub mod units;
/// The variable-length integer coding the index's runs are written in.
pub mod varint;
#[cfg(feature = "json")]
pub mod view;
pub mod writer;

pub use build::{IndexOptions, IndexReport, build_index, open_or_build, open_or_build_observed};
pub use error::{ErrorCode, ExitClass, IndexError, Limit};
pub use reader::{DecodeNeeds, Index, LayerNameEntry};
pub use sizing::QuerySizing;
pub use writer::IndexWriter;
