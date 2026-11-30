// SPDX-License-Identifier: MIT OR Apache-2.0
//! Watching a build: what its scan finds, as it finds it.
//!
//! A build reduces every cell to a record (`build::scan`) and writes an index from the records. A
//! [`BuildObserver`] sees each of those records the moment its cell has been scanned, so that a
//! preview (see [`crate::skeleton::Skeleton`]) can fill in while the index is still being made.
//! For non-strict and gzip-wrapped OASIS this is the only way a preview learns anything: the
//! stream is read once, in order, by the build and never split or read in segments.
//!
//! The observer runs on the build's threads, in no fixed order when the build is parallel, and
//! must return quickly: the scan waits for it. It is told nothing the build did not already hold,
//! and it cannot change the index; a build with and without one writes the same bytes.
use std::ops::Range;
use std::path::Path;

use rectilis_geom::{Point, Rect};

use crate::format::{TileRecord, TileSummaryRecord};
use crate::model::LayerKey;
use crate::source::InstanceRaw;

// The name of a cell as the file gave it: an observer is handed it, so it names it from here.
pub use crate::source::CellName;

/// The most instances of one cell a [`ScannedCell`] carries.
pub const OBSERVED_INSTANCES: usize = 4_096;

/// The most explicit repetition offsets all the instances of one [`ScannedCell`] carry between
/// them. An instance whose repetition would pass it ends the list (`instances_truncated`).
pub const OBSERVED_OFFSETS: usize = 65_536;

/// The boxes of shapes a scan hands the observer at a time: the size of the fixed buffer each scan
/// worker keeps, about 40 KiB. It is part of the per-worker transient allowance that already caps
/// the number of workers, and is charged to nothing, so whether a build is refused never depends on
/// an observer being attached or on the thread count.
pub const OBSERVED_BOXES: usize = 1_024;

/// The tiles of one cell, as the build has just written them into the section files it will
/// publish (see [`BuildObserver::tiles_written`]). Everything is a copy of what the index will
/// hold, so a reader of these parts sees what a query of the finished index sees.
#[derive(Clone, Copy, Debug)]
pub struct WrittenTiles<'a> {
    /// The tile data section file. The file is append-only until Publish, flushed, and
    /// `records[i].data_offset` and `data_len` are relative to it.
    pub section: &'a Path,
    /// The cell's tile directory, in directory order (by level, row, column, part).
    /// `summary_first` is relative to `summaries`, not to the index's summary section.
    pub records: &'a [TileRecord],
    /// The summaries of the records, one run per record, in order.
    pub summaries: &'a [TileSummaryRecord],
    /// For each record the `(offset, length, crc32)` of its coverage grids in `coverage_section`;
    /// a length of 0 means the part has none.
    pub coverage: &'a [(u64, u32, u32)],
    /// The coverage data section file, flushed, which `coverage` points into.
    pub coverage_section: &'a Path,
    /// Where the cell's tile quadtree is rooted, its side as a power of two and its deepest
    /// level: what the tile positions in `records` are relative to.
    pub root: Point,
    /// The base-two logarithm of a leaf tile's side, in database units.
    pub log2_side: u8,
    /// The level the leaf tiles are at, the root being level 0.
    pub leaf_level: u8,
}

/// One cell, as its scan left it.
#[derive(Clone, Debug)]
pub struct ScannedCell<'a> {
    /// The name the file gave the cell: a number for OASIS that names its cells by reference
    /// number, whose name arrives later through [`BuildObserver::names`].
    pub name: &'a CellName,
    /// The cell's bytes in the source (empty past its start for a gzip-wrapped file).
    pub source_range: Range<u64>,
    /// The box of the cell's own shapes and texts, repetitions expanded.
    pub own_bbox: Option<Rect>,
    /// Shape records of the cell (texts are not counted).
    pub shape_records: u64,
    /// The layers the cell's shapes and texts use, ascending.
    pub layers: &'a [LayerKey],
    /// The cell's first instances, in file order: at most [`OBSERVED_INSTANCES`], and fewer when
    /// their repetitions together hold more than [`OBSERVED_OFFSETS`] explicit offsets.
    pub instances: &'a [InstanceRaw],
    /// The cell places more than `instances` holds.
    pub instances_truncated: bool,
}

/// What a build tells whoever is watching it. Every method does nothing unless overridden.
///
/// Methods are called from the build's worker threads, so an implementation is `Sync`.
pub trait BuildObserver: Sync {
    /// The build is waiting for another process's lock on the index (`true`, once), or has got it
    /// after waiting (`false`).
    fn waiting_for_lock(&self, _waiting: bool) {}

    /// A cell has been scanned. Called once for each cell the file defines, as soon as its scan
    /// is done.
    fn cell(&self, _cell: &ScannedCell<'_>) {}

    /// The cellname table of the file as `(name, reference number)`, once the scan is over (empty
    /// when the file names its cells in place). Called once, after the last [`cell`](Self::cell),
    /// for every kind of file, strict OASIS and GDSII included. It is in effect the end-of-scan
    /// signal, and it is not called when the scan fails or is cancelled.
    fn names(&self, _cells: &[(String, u64)]) {}

    /// Whether the observer wants the geometry of each cell as the build makes it:
    /// [`shape_boxes`](Self::shape_boxes) while a cell is scanned, [`tiles_written`](Self::tiles_written)
    /// as a cell's tiles land and [`publishing`](Self::publishing). The build calls none of the
    /// three for an observer that says no, and makes the same index either way.
    fn wants_progressive(&self) -> bool {
        false
    }

    /// The bounding boxes of shapes of `cell` the scan has just read, in file order, with the
    /// layer of each. Called, only when [`wants_progressive`](Self::wants_progressive) is true,
    /// from the thread scanning the cell: each time the worker's buffer of [`OBSERVED_BOXES`]
    /// entries is full, and once more for what is left before [`cell`](Self::cell) is called for
    /// the cell. `reached` is the offset the scan has got to: in the source, or in the inflated stream
    /// of a gzip-wrapped file (where it can pass the file's length).
    ///
    /// A repeated shape is handed over as the boxes of its copies when it has few, and as a
    /// few boxes of the same total area spread over the repetition's extent when it has many.
    /// Texts are not handed over. The calls for one cell come from one thread, but different cells
    /// may be scanned at once.
    fn shape_boxes(&self, _cell: &CellName, _reached: u64, _boxes: &[(LayerKey, Rect)]) {}

    /// The tiles of `cell` (its resolved name) are written into the section files of the index
    /// being built. Called after the cell's parts have been copied there and the files flushed,
    /// only when [`wants_progressive`](Self::wants_progressive) is true. The files are not yet
    /// part of the index and are deleted or moved when the build ends: see
    /// [`publishing`](Self::publishing).
    fn tiles_written(&self, _cell: &str, _tiles: &WrittenTiles<'_>) {}

    /// The build is about to move its section files into the index (and, when it ends in failure
    /// or is cancelled, to delete them). An observer holding a handle to a section file drops it
    /// before it returns, so none outlives its file and the build's disk bound (the index plus
    /// the source) holds. Called only when [`wants_progressive`](Self::wants_progressive) is true.
    fn publishing(&self) {}

    /// Whether [`cell`](Self::cell) does anything. The build skips the work of making a
    /// [`ScannedCell`] when it does not. Leave it as it is for an observer that uses `cell`.
    #[doc(hidden)]
    fn observes_cells(&self) -> bool {
        true
    }
}

/// The observer of a build nobody watches.
pub(crate) struct NoObserver;

impl BuildObserver for NoObserver {
    fn observes_cells(&self) -> bool {
        false
    }
}
