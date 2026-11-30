// SPDX-License-Identifier: MIT OR Apache-2.0
//! The build pipeline: one bounded pass over a layout that writes its index.
//!
//! 1. Probe: stat and map the source and open it as a GDSII or OASIS stream.
//! 2. Scan: reduce every cell to its box, counts and instance list (spilled to disk), in parallel
//!    where the format allows it (strict OASIS by `S_CELL_OFFSET`, GDSII by structure span) and by
//!    one sequential scan where it does not.
//! 3. Hierarchy: names, ghost cells, order, bounding boxes and depths.
//! 4. Instances: each cell's instances as Hilbert-ordered blocks under a packed R-tree.
//! 5. Tiles: the shapes of big cells as compressed tiles.
//! 6. Publish: the small sections, a last check that the source did not move, then rename.
//!
//! Temporary files are compact and short-lived: spilled instances and sorted tile runs are
//! DEFLATEd, and each is deleted as soon as its last reader is done (a segment at a time for runs
//! and tile output, a segment per few cells for spills), and the section files are moved into the
//! index tail first. The disk held at once stays within the source size past the finished index
//! (`IndexReport::work_peak_bytes`).
//!
//! Workers return what they computed and the thread that called [`build_index`] writes it in cell
//! order, so the index is the same whatever the number of threads.
//!
//! Cancelling (`IndexOptions::cancel`): see the checks listed there. One thing is not cancellable:
//! the whole-file inflate of a gzip-wrapped source (in `Source::scan`, the OASIS stream's open and
//! `tile_by_scan`), which the stream reader does in one call. `memory_budget / 8` caps both the
//! compressed size (`Source::check_inflatable`) and each inflate's output
//! (`IndexOptions::effective_read_for`), so one inflate is at most about 256 MiB of output at the
//! default budget, and a build may inflate up to three times. The wait therefore grows with the
//! budget rather than staying under a fixed time: around a second per inflate at the default, many
//! seconds with a budget of tens of GiB. A caller that must close at once detaches the build thread
//! instead of joining it.
mod budget;
mod hierarchy;
mod instances;
mod scan;
mod segments;
mod spill;
mod tiling;

use std::collections::{BTreeSet, HashMap, HashSet};
use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use rayon::prelude::*;
use rectilis_oasis::ReadOptions;
use zerocopy::FromZeros;
use zerocopy::little_endian::{I64, U32, U64};

use crate::blocks::BLOCK_SPLIT_RAW;
use crate::disk::DiskMeter;
use crate::error::IndexError;
use crate::format::*;
use crate::hash::source_stat;
use crate::layers::LayerEntry;
use crate::map::Mapped;
use crate::model::{CancelFlag, LayerKey};
use crate::observe::{BuildObserver, NoObserver, WrittenTiles};
use crate::properties::{CellProperties, FILE_PROPERTIES};
use crate::reader::Index;
use crate::source::{SkipCounts, Source};
use crate::store::{Freshness, IndexLock, check_open, locate};
use crate::writer::IndexWriter;
use scan::Qualify;
use tiling::{TextIds, TileParams, TiledCell};

type Result<T> = std::result::Result<T, IndexError>;

/// How many spill blocks the builds of this process have inflated. Only for tests.
#[doc(hidden)]
pub fn spill_inflations() -> u64 {
    spill::inflations()
}

/// A cell whose instances weigh no more than this (see `scan::INSTANCE_BYTES`) is encoded in a
/// window with others.
const SMALL_CELL_BYTES: u64 = 1 << 20;

/// The most weight of instances a window holds.
const WINDOW_BYTES: u64 = 8 << 20;

/// The end of the window of cells whose instances are encoded together, starting at `at`. A cell
/// that is big, a ghost (past `cells`) or alone in its window is encoded on its own thread.
fn instance_window(cells: &[scan::CellScan], at: usize, workers: usize) -> usize {
    if workers < 2 || at >= cells.len() || cells[at].weight > SMALL_CELL_BYTES {
        return at + 1;
    }
    let (mut end, mut weight) = (at, 0u64);
    while end < cells.len()
        && end - at < workers * 256
        && cells[end].weight <= SMALL_CELL_BYTES
        && weight + cells[end].weight <= WINDOW_BYTES
    {
        weight += cells[end].weight;
        end += 1;
    }
    end.max(at + 1)
}

/// The smallest `leaf_target_shapes` used.
const MIN_LEAF_TARGET: u64 = 64;

/// The smallest `leaf_target_raw_bytes` used.
const MIN_LEAF_RAW: u64 = 4_096;

const TOOL_VERSION: &str = concat!("rectilis-index ", env!("CARGO_PKG_VERSION"));

/// Tile buffers are sized for at most this many workers, whatever the thread count, so that the
/// index does not depend on it; more threads than this are not used.
const MAX_WORKERS: usize = 64;

/// The least memory budget a caller may give, on the command line, in Python or in C: under it
/// the limits the readers and the queries take from the budget would be raised to floors of
/// their own, so the budget would bound nothing it says it does. The engine's own tests build
/// with less, through the field directly.
pub const MIN_MEMORY_BUDGET: u64 = 64 << 20;

#[derive(Clone, Debug)]
/// What a build is held to: its memory, its threads, and what it does when an index is
/// already there.
pub struct IndexOptions {
    /// Memory the build keeps within, in bytes. A caller's budget is set through
    /// [`with_memory_budget`](Self::with_memory_budget), which holds it to
    /// [`MIN_MEMORY_BUDGET`].
    pub memory_budget: u64,
    /// A cell with at least this many shape and text records together is tiled.
    pub tile_threshold_shapes: u64,
    /// A cell whose raw tile bytes reach this is tiled whatever its record count, so that a cell
    /// of few but enormous records is not read whole by every query. Below about twice
    /// `leaf_target_raw_bytes` this buys nothing, a cell cut into one leaf being a cell read
    /// whole.
    ///
    /// A mebibyte by default, which is four leaves at the default `leaf_target_raw_bytes`. Chosen
    /// by measurement over three cells the record threshold cannot see, each far under 65,536
    /// records, querying a corner against the whole cell:
    ///
    /// | cell | corner, untiled | corner, tiled | whole cell |
    /// |------|-----------------|---------------|------------|
    /// | 2,000 records x 200 points | 10.5ms | **0.9ms** | 25.7ms to 13.2ms |
    /// | 400 x 2,000 | 15.1ms | **4.6ms** | 30.1ms to 28.4ms |
    /// | 40 x 20,000 | 14.9ms | **5.5ms** | 29.6ms to 33.0ms |
    ///
    /// The last column is the cost and it is stated rather than buried: a cell read *whole* can be
    /// about a tenth slower once tiled, since a full read then pays the tiles. That is the trade,
    /// and it is taken because a cell this big being read whole is the case tiling exists to stop.
    /// 4 MiB catches none of these three and 512 KiB does nothing more than a mebibyte.
    ///
    /// Nothing in the public corpus crosses it: caravel and a 1 GB hierarchical fixture tile the
    /// same cells, to the same index size and build time, at every threshold measured. Both are
    /// hierarchies of small cells, so neither can reach this - the case is a cell of few enormous
    /// records, which is what OPC'd, analog and photonic geometry looks like.
    pub tile_threshold_bytes: u64,
    /// The most shapes a leaf tile is sized to hold, whatever their size; values under 64 are
    /// treated as 64, so that a cell's tile directory cannot grow to a record per tile. Leaf
    /// tiles are sized by `leaf_target_raw_bytes`; this only matters for shapes smaller than
    /// `leaf_target_raw_bytes / leaf_target_shapes` (4 bytes by default).
    pub leaf_target_shapes: u64,
    /// The raw tile bytes a leaf tile is sized to hold, estimated from the scan; values under
    /// 4096 are treated as 4096. A bigger leaf gives the compressor more context and the
    /// directory fewer records; a smaller one reads less per query.
    pub leaf_target_raw_bytes: u64,
    /// The deepest tile level (at most 31).
    pub max_tile_levels: u8,
    /// Tile every cell.
    pub tile_all: bool,
    /// Worker threads; 0 for the `rayon` default. At most 64 are used.
    pub threads: usize,
    /// The limits reading the source is held to.
    pub read: ReadOptions,
    /// Build even if the index is fresh.
    pub force: bool,
    /// Ends the build early, from any thread, with `IndexError::Cancelled`. It is looked at while
    /// the build waits for the lock, before each cell and every 65,536 elements inside one, at
    /// every block the scan spills and every run, merge and tile part of tiling, and at every
    /// chunk the publish step copies. A cancelled build removes its work files and its temporary
    /// index and releases the lock; a fresh index is never touched.
    pub cancel: Option<CancelFlag>,
}

/// `Err(Cancelled)` once `flag` is set.
pub(crate) fn check_cancel(flag: Option<&CancelFlag>) -> Result<()> {
    if flag.is_some_and(CancelFlag::is_cancelled) {
        Err(IndexError::Cancelled)
    } else {
        Ok(())
    }
}

impl Default for IndexOptions {
    fn default() -> IndexOptions {
        IndexOptions {
            memory_budget: 2 << 30,
            tile_threshold_shapes: 65_536,
            tile_threshold_bytes: 1 << 20,
            leaf_target_shapes: 65_536,
            leaf_target_raw_bytes: 262_144,
            max_tile_levels: 10,
            tile_all: false,
            threads: 0,
            read: ReadOptions {
                max_inflated_bytes: u64::MAX,
                inflate_base: 64 << 20,
                max_inflation_ratio: 64,
                ..ReadOptions::default()
            },
            force: false,
            cancel: None,
        }
    }
}

impl IndexOptions {
    /// These options with a caller's memory budget, or `MemoryBudgetTooSmall` when it is under
    /// [`MIN_MEMORY_BUDGET`]. Every surface sets the budget it is given through this, so a budget
    /// is accepted or refused the same way whichever surface it was given to, and before an index
    /// is opened rather than only when one has to be built.
    pub fn with_memory_budget(self, budget: u64) -> Result<IndexOptions> {
        if budget < MIN_MEMORY_BUDGET {
            return Err(IndexError::MemoryBudgetTooSmall { budget });
        }
        Ok(IndexOptions {
            memory_budget: budget,
            ..self
        })
    }

    fn workers(&self) -> usize {
        let n = if self.threads == 0 {
            rayon::current_num_threads()
        } else {
            self.threads
        };
        n.clamp(1, MAX_WORKERS)
    }

    /// `read` with the largest record held at once capped at `memory_budget / (4 * threads)`
    /// (and at least 1 MiB, so a small budget does not refuse ordinary records).
    pub fn effective_read(&self) -> ReadOptions {
        let cap = (self.memory_budget / (4 * self.workers() as u64)).max(1 << 20);
        ReadOptions {
            max_record_bytes: self.read.max_record_bytes.min(cap),
            ..self.read
        }
    }

    /// [`effective_read`](Self::effective_read) for the file `bytes`; a gzip-wrapped file is also
    /// inflated to no more than an eighth of the budget (at least 1 MiB). The inflated bytes are
    /// held for the whole build, in a buffer that may be up to twice what it holds, beside the
    /// queues of tiling; the reader's own cap (`inflate_base` plus a ratio per compressed byte)
    /// would let a small file inflate to many times the budget. The cap is not set for a file
    /// that is not gzip-wrapped, because the same limit bounds each of its CBLOCKs.
    pub fn effective_read_for(&self, bytes: &[u8]) -> ReadOptions {
        let read = self.effective_read();
        if !bytes.starts_with(&[0x1F, 0x8B]) {
            return read;
        }
        ReadOptions {
            max_inflated_bytes: read
                .max_inflated_bytes
                .min((self.memory_budget / 8).max(1 << 20)),
            ..read
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "json", derive(serde::Serialize))]
/// A stage of the build, in the order they run.
pub enum Phase {
    /// Reading the source's header to see what it is.
    Probe,
    /// Walking the source to find its cells and name tables.
    Scan,
    /// Resolving the cells into ids and ordering them.
    Hierarchy,
    /// Encoding each cell's placements into blocks and trees.
    Instances,
    /// Encoding each cell's shapes into tiles.
    Tiles,
    /// Copying the sections into the index and writing its header.
    Publish,
}

#[derive(Clone, Copy, Debug)]
/// How far the build has come, as its progress callback is told.
pub struct Progress {
    /// Which phase is running.
    pub phase: Phase,
    /// How much of it is done, in whatever that phase counts.
    pub done: u64,
    /// How much there is, or 0 where the phase cannot say yet.
    pub total: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "json", derive(serde::Serialize))]
/// Why the build ran, or did not.
pub enum BuildReason {
    /// The index was already there and described this source, so nothing was built.
    Fresh,
    /// There was no index.
    Missing,
    /// The source had changed since the index was built.
    Stale,
    /// The index did not say what an index says.
    Corrupt,
    /// The index was written to another version of the format.
    WrongVersion,
    /// A caller asked for a build whatever was there.
    Forced,
}

#[derive(Clone, Debug)]
#[cfg_attr(feature = "json", derive(serde::Serialize))]
/// What a build did, which is what `rectilis index` prints and what a test asserts on.
pub struct IndexReport {
    /// Where the index is.
    pub index_path: PathBuf,
    /// Whether anything was built; false when the index was already fresh.
    pub built: bool,
    /// Why.
    pub reason: BuildReason,
    /// How long each phase took, in milliseconds, in the order they ran.
    pub phase_ms: Vec<(Phase, u64)>,
    /// The source's length.
    pub source_bytes: u64,
    /// The index's length.
    pub index_bytes: u64,
    /// How much of it is tile data.
    pub tile_bytes: u64,
    /// The cell, layer-count, layer, string and text-table sections.
    pub tables_bytes: u64,
    /// The most the build charged to the share of the memory budget that its per-cell and
    /// per-name tables may take: an estimate of what it holds, in memory, until it is done.
    pub table_memory_bytes: u64,
    /// `tile_bytes / source_bytes`; 0 for an empty source.
    pub tile_ratio: f64,
    /// `tables_bytes / source_bytes`; 0 for an empty source.
    pub tables_ratio: f64,
    /// How much of it is instance data.
    pub instance_bytes: u64,
    /// Every cell, ghosts included.
    pub cells: u32,
    /// The first 20 ghost cells by name.
    pub ghost_cells: Vec<String>,
    /// How many cells are placed but never defined.
    pub ghost_count: u32,
    /// Instance records, repetitions not expanded.
    pub instances: u64,
    /// How many cells had their shapes tiled.
    pub tiled_cells: u32,
    /// How many tile parts were written.
    pub tiles: u64,
    /// The first few cells that were too big to tile, by name.
    pub untiled_oversize_cells: Vec<String>,
    /// The most bytes any cell's tile queue held at once (at most the cell's share of the
    /// budget, or one record).
    pub tiling_peak_bytes: u64,
    /// The most disk the build held at once: its work files plus the part of the index file
    /// written so far. Add the final index's size, minus the part already counted, to
    /// compare with the free space a build needs: see the README.
    pub work_peak_bytes: u64,
    /// How far past what it held when it began the publish step went (the section files being
    /// moved into the index): a chunk, not a section.
    #[doc(hidden)]
    pub publish_extra_bytes: u64,
    /// How many times the build read the whole source in one sequential pass (`Source::scan`):
    /// 1 for non-strict OASIS, one more when it is gzip-wrapped, 0 for strict OASIS and GDSII,
    /// whose cells are read by their spans. 0 when no build was made.
    pub source_scans: u32,
    /// `None` for GDSII.
    pub strict: Option<bool>,
    /// The source holds at least one OASIS CBLOCK.
    pub cblock: bool,
    /// The source arrived gzip-wrapped.
    pub gzip: bool,
    /// How many worker threads the build used.
    pub threads: usize,
    /// What the build passed over because this engine does not keep it.
    pub skipped: SkipCounts,
    /// Anything the build wants a reader to know that is not a failure.
    pub warnings: Vec<String>,
}

impl IndexReport {
    /// Sets the two ratios from the byte counts, once those are final.
    fn set_ratios(&mut self) {
        let of_source = |n: u64| {
            if self.source_bytes == 0 {
                0.0
            } else {
                n as f64 / self.source_bytes as f64
            }
        };
        self.tile_ratio = of_source(self.tile_bytes);
        self.tables_ratio = of_source(self.tables_bytes);
    }

    fn new(index_path: &Path, built: bool, reason: BuildReason) -> IndexReport {
        IndexReport {
            index_path: index_path.to_owned(),
            built,
            reason,
            phase_ms: Vec::new(),
            source_bytes: 0,
            index_bytes: 0,
            tile_bytes: 0,
            tables_bytes: 0,
            table_memory_bytes: 0,
            tile_ratio: 0.0,
            tables_ratio: 0.0,
            instance_bytes: 0,
            cells: 0,
            ghost_cells: Vec::new(),
            ghost_count: 0,
            instances: 0,
            tiled_cells: 0,
            tiles: 0,
            untiled_oversize_cells: Vec::new(),
            tiling_peak_bytes: 0,
            work_peak_bytes: 0,
            publish_extra_bytes: 0,
            source_scans: 0,
            strict: None,
            cblock: false,
            gzip: false,
            threads: 0,
            skipped: SkipCounts::default(),
            warnings: Vec::new(),
        }
    }
}

/// What every phase shares.
pub(crate) struct Ctx<'a> {
    pub src: &'a Source<'a>,
    pub opts: &'a IndexOptions,
    pub work: &'a Path,
    pub pool: &'a rayon::ThreadPool,
    pub mapped: &'a Mapped,
    /// The disk the build holds, work files and index file together.
    pub meter: &'a Arc<DiskMeter>,
    /// The per-cell and per-name tables, charged to the memory budget.
    tables: &'a budget::TableBudget,
    /// Told of each cell as its scan ends.
    pub observer: &'a dyn BuildObserver,
}

/// A directory for the build's spill files, removed when dropped.
struct WorkDir(PathBuf);

impl WorkDir {
    fn create(beside: &Path) -> io::Result<WorkDir> {
        let mut p: OsString = beside.as_os_str().to_owned();
        p.push(".work");
        let p = PathBuf::from(p);
        fs::create_dir_all(&p)?;
        Ok(WorkDir(p))
    }
}

impl Drop for WorkDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Laps {
    last: Instant,
    out: Vec<(Phase, u64)>,
}

impl Laps {
    fn lap(&mut self, phase: Phase) {
        let now = Instant::now();
        self.out
            .push((phase, now.duration_since(self.last).as_millis() as u64));
        self.last = now;
    }
}

/// Writes the index for `source` to `temp`, which the caller renames into place.
fn build_to(
    source: &Path,
    temp: &Path,
    work: &Path,
    opts: &IndexOptions,
    progress: &mut dyn FnMut(Progress),
    observer: &dyn BuildObserver,
    report: &mut IndexReport,
) -> Result<()> {
    let mut laps = Laps {
        last: Instant::now(),
        out: Vec::new(),
    };
    progress(Progress {
        phase: Phase::Probe,
        done: 0,
        total: 1,
    });
    let (len0, mtime0) = source_stat(source)?;
    let mapped = Mapped::open(source)?;
    mapped.advise_sequential();
    let src = Source::open(mapped.bytes(), &opts.effective_read_for(mapped.bytes()))?
        .with_memory_budget(opts.memory_budget);
    src.check_inflatable(opts.memory_budget)?;
    let gzip = src.is_gzip();
    let strict = match &src {
        Source::Oasis { features, .. } => Some(features.strict),
        Source::Gds { .. } => None,
    };
    let tile_all = opts.tile_all || gzip;
    report.gzip = gzip;
    report.strict = strict;
    report.source_bytes = len0;
    if gzip {
        report.warnings.push(
            "a gzip-wrapped file cannot be read one cell at a time, so every cell is tiled and \
             random access to the source is not available; gunzip the file for a smaller index"
                .to_string(),
        );
    }
    let workers = opts.workers();
    report.threads = workers;
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(workers)
        .build()
        .map_err(io::Error::other)?;
    let meter = Arc::new(DiskMeter::default());
    let tables = budget::TableBudget::new(opts.memory_budget, opts.cancel.clone());
    let ctx = Ctx {
        src: &src,
        opts,
        work,
        pool: &pool,
        mapped: &mapped,
        meter: &meter,
        tables: &tables,
        observer,
    };
    let cancel = opts.cancel.as_ref();
    check_cancel(cancel)?;
    laps.lap(Phase::Probe);

    // Scan.
    let qualify = Qualify {
        all: tile_all,
        threshold: opts.tile_threshold_shapes,
        bytes: opts.tile_threshold_bytes,
    };
    let mut scanned = scan::scan_cells(&ctx, qualify, progress)?;
    report.skipped = scanned.skipped.clone();
    report.cblock = scanned.cblock;
    check_cancel(cancel)?;
    laps.lap(Phase::Scan);

    // Hierarchy.
    progress(Progress {
        phase: Phase::Hierarchy,
        done: 0,
        total: scanned.cells.len() as u64,
    });
    let hier = hierarchy::resolve(&scanned, opts.cancel.as_ref())?;
    let total_cells = hier.names.len();
    if u32::try_from(total_cells).is_err() {
        return Err(IndexError::Unsupported(
            "more than 2^32 cells (counting the ones only placed)".to_string(),
        ));
    }
    tables.charge(
        hier.names[hier.defined..]
            .iter()
            .map(|n| budget::CELL_BYTES + budget::string_bytes(n.len()))
            .sum::<u64>()
            + 8 * hier.chunk_map.iter().map(Vec::len).sum::<usize>() as u64,
        "cell tables",
    )?;
    let mut w = IndexWriter::create_metered(work, meter.clone())?;
    w.set_cancel(opts.cancel.clone());
    let name_ids: Vec<u32> = hier.names.iter().map(|n| w.strings().intern(n)).collect();
    // The entries of the file's textstring table that some cell refers to; the rest are not
    // kept. A tiled cell's tiles name strings by id, so those need an id; a cell read from the
    // source (untiled, or left untiled for a record too big) finds its strings by number, so
    // those also go in the index's text table (see `read_numbers` below).
    let used: HashSet<u64> = scanned
        .cells
        .iter()
        .flat_map(|c| c.text_numbers.iter().copied())
        .collect();
    let used_bytes = used.len() as u64 * budget::NUMBER_SET_BYTES;
    tables.charge(used_bytes, "label strings")?;
    let wanted: Vec<(u64, String)> = match src.strict_text_strings(&used)? {
        Some(strict) => strict,
        None => std::mem::take(&mut scanned.texts)
            .into_iter()
            .filter(|(n, _)| used.contains(n))
            .collect(),
    };
    tables.charge(
        wanted
            .iter()
            .map(|(_, s)| budget::string_bytes(s.len()) + 16)
            .sum::<u64>(),
        "label strings",
    )?;
    drop(used);
    tables.release(used_bytes);
    let numbers: HashMap<u64, u32> = wanted
        .iter()
        .map(|(n, s)| (*n, w.strings().intern(s)))
        .collect();
    drop(wanted);
    for cell in &mut scanned.cells {
        for s in std::mem::take(&mut cell.texts) {
            w.strings().intern(&s);
        }
    }
    progress(Progress {
        phase: Phase::Hierarchy,
        done: total_cells as u64,
        total: total_cells as u64,
    });
    laps.lap(Phase::Hierarchy);

    // The LAYERNAME records, in file order.
    let layer_names: Vec<LayerNameRecord> = scanned
        .layer_names
        .iter()
        .map(|l| LayerNameRecord {
            name: U32::new(w.strings().intern(&l.name)),
            flags: U32::new(if l.text { LAYER_NAME_TEXT } else { 0 }),
            layer_lo: U64::new(l.layers.0),
            layer_hi: U64::new(l.layers.1),
            datatype_lo: U64::new(l.types.0),
            datatype_hi: U64::new(l.types.1),
            pad: U64::new(0),
        })
        .collect();
    w.set_layer_names(&layer_names);
    drop(layer_names);

    // The layer table: every layer any defined cell counts, ascending.
    let layer_keys: Vec<LayerKey> = scanned.cells[..hier.defined]
        .iter()
        .flat_map(|c| c.counts.keys().map(|&(key, _)| key))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    w.set_layers(&layer_keys);

    // Instances, and the cell records.
    let source_len = mapped.len() as u64;
    let mut instance_total = 0u64;
    // A chunk's spill file is deleted once the last cell in it has been written.
    let mut chunk_cells: HashMap<u32, usize> = HashMap::new();
    for c in &scanned.cells[..hier.defined] {
        *chunk_cells.entry(c.chunk).or_default() += 1;
    }
    let mut spill_reader = spill::SpillReader::default();
    let mut next = 0usize;
    while next < total_cells {
        check_cancel(cancel)?;
        // Small cells are encoded a window at a time on the pool; their blocks are compressed one
        // by one, which is most of the work for a cell of a few placements. The window is written
        // in cell order, so the index is the same.
        let end = instance_window(&scanned.cells[..hier.defined], next, workers);
        let mut encoded: Vec<instances::EncodedInstances> = if next >= hier.defined {
            Vec::new()
        } else if end - next == 1 {
            let scan = &scanned.cells[next];
            vec![instances::encode_instances(
                &ctx,
                &hier,
                next,
                scan,
                &scanned.spills[scan.chunk as usize],
                &mut spill_reader,
            )?]
        } else {
            // One reader to a run of cells, so that the cells that share a spill block inflate
            // it once.
            let ids: Vec<usize> = (next..end).collect();
            let runs: Vec<&[usize]> = ids.chunks(ids.len().div_ceil(workers)).collect();
            let encoded = pool.install(|| {
                runs.par_iter()
                    .map(|run| {
                        let mut reader = spill::SpillReader::default();
                        run.iter()
                            .map(|&id| {
                                let scan = &scanned.cells[id];
                                instances::encode_instances(
                                    &ctx,
                                    &hier,
                                    id,
                                    scan,
                                    &scanned.spills[scan.chunk as usize],
                                    &mut reader,
                                )
                            })
                            .collect::<Result<Vec<_>>>()
                    })
                    .collect::<Result<Vec<_>>>()
            })?;
            encoded.into_iter().flatten().collect()
        };
        // The cells' records are all in memory now; nothing before them is read again.
        for scan in &scanned.cells[next.min(hier.defined)..end.min(hier.defined)] {
            if scan.instance_count > 0 {
                scanned.spills[scan.chunk as usize].free_before(
                    scan.spill.end,
                    &mut spill_reader,
                    &meter,
                );
            }
        }
        let mut encoded = encoded.drain(..);
        for (id, &name_id) in name_ids.iter().enumerate().take(end).skip(next) {
            check_cancel(cancel)?;
            if id % 1024 == 0 {
                progress(Progress {
                    phase: Phase::Instances,
                    done: id as u64,
                    total: total_cells as u64,
                });
            }
            let mut rec = CellRecord::new_zeroed();
            rec.name = U32::new(name_id);
            if id >= hier.defined {
                rec.flags = U32::new(CELL_GHOST);
                let (first, _) = w.push_layer_counts(&[]);
                rec.layer_first = U64::new(first);
                w.push_child_counts(&[]);
                w.push_cell(&rec);
                continue;
            }
            let held = std::mem::replace(
                &mut scanned.cells[id].properties,
                scan::HeldProperties::None,
            );
            if let scan::HeldProperties::Encoded(blocks) = held.finish(&scanned.property_tables) {
                for b in &blocks {
                    w.push_property_block(id as u32, b);
                }
            }
            let scan = &scanned.cells[id];
            let ins = instances::write_instances(&mut w, encoded.next().expect("one per cell"));
            if let Some(left) = chunk_cells.get_mut(&scan.chunk) {
                *left -= 1;
                if *left == 0 {
                    scanned.spills[scan.chunk as usize].free_all(&mut spill_reader, &meter);
                }
            }
            w.push_child_counts(&ins.children);
            let layers: Vec<LayerEntry> = scan
                .counts
                .iter()
                .map(|(&(key, text), &(records, expanded))| LayerEntry {
                    id: layer_keys
                        .binary_search(&key)
                        .expect("every counted layer is in the table")
                        as u32,
                    text,
                    records,
                    expanded,
                })
                .collect();
            let (layer_first, layer_count) = w.push_layer_counts(&layers);
            if !gzip {
                rec.source_start = U64::new(scan.range.start.min(source_len));
                rec.source_end = U64::new(scan.range.end.min(source_len));
            }
            let mut flags = 0;
            if let Some(b) = hier.bbox[id] {
                flags |= CELL_HAS_BBOX;
                rec.bbox_min_x = I64::new(b.min.x);
                rec.bbox_min_y = I64::new(b.min.y);
                rec.bbox_max_x = I64::new(b.max.x);
                rec.bbox_max_y = I64::new(b.max.y);
            }
            rec.flags = U32::new(flags);
            rec.shape_records = U64::new(scan.shape_records);
            rec.text_records = U64::new(scan.text_records);
            rec.instance_count = U64::new(scan.instance_count);
            rec.layer_first = U64::new(layer_first);
            rec.layer_count = U32::new(layer_count);
            rec.depth_below = U32::new(hier.depth[id]);
            rec.tree_first = U32::new(ins.tree_first);
            rec.tree_count = U32::new(ins.tree_count);
            rec.block_first = U32::new(ins.block_first);
            rec.block_count = U32::new(ins.block_count);
            rec.ghost_block_count = U32::new(ins.ghost_block_count);
            report.instance_bytes += ins.bytes;
            instance_total += scan.instance_count;
            w.push_cell(&rec);
        }
        next = end;
    }
    report.instances = instance_total;
    let file_properties = CellProperties {
        cell: std::mem::take(&mut scanned.file_properties)
            .iter()
            .map(|p| p.resolve(&scanned.property_tables))
            .collect(),
        elements: Vec::new(),
    };
    w.push_properties(FILE_PROPERTIES, &file_properties);
    progress(Progress {
        phase: Phase::Instances,
        done: total_cells as u64,
        total: total_cells as u64,
    });
    laps.lap(Phase::Instances);

    // Tiles.
    let jobs: Vec<usize> = (0..hier.defined)
        .filter(|&i| {
            qualify.tiles(
                scanned.cells[i].shape_records,
                scanned.cells[i].text_records,
                scanned.cells[i].tile_raw_bytes,
            )
        })
        .collect();
    progress(Progress {
        phase: Phase::Tiles,
        done: 0,
        total: jobs.len() as u64,
    });
    // Cells tiled at once: each holds the part it is building, the `FINISH_AHEAD` parts a helper
    // is compressing or has waiting while its runs are merged, or else its share of the queue.
    // Half of what the tables leave of the budget.
    let tiling_budget = opts.memory_budget.saturating_sub(tables.used()) / 2;
    let in_flight =
        usize::try_from(tiling_budget / ((1 + tiling::FINISH_AHEAD as u64) * BLOCK_SPLIT_RAW))
            .unwrap_or(usize::MAX)
            .clamp(1, workers);
    let params = TileParams {
        leaf_target_shapes: opts.leaf_target_shapes.max(MIN_LEAF_TARGET),
        leaf_target_raw_bytes: opts.leaf_target_raw_bytes.max(MIN_LEAF_RAW),
        max_tile_levels: opts.max_tile_levels.min(31),
        share: (tiling_budget / MAX_WORKERS as u64).max(1 << 20),
        // A constant, not a share of the budget: where a tile's parts end decides the order a
        // query meets its records in, and so what it draws, which must not depend on the budget
        // the index was built with. A small budget runs fewer cells at once instead.
        part_raw: BLOCK_SPLIT_RAW,
        // Only when few cells share the workers does one cell fan its merges out.
        merge_jobs: (workers / in_flight.min(jobs.len().max(1))).max(1),
    };
    let mut tile_count = 0u64;
    let mut done = 0u64;
    // Cells that qualified but were left untiled because a record was too big for a part.
    let mut oversize = vec![false; scanned.cells.len()];
    // The observer, when it wants to read each cell's tiles as they land.
    let progressive: Option<&dyn BuildObserver> = observer.wants_progressive().then_some(observer);
    let mut write = |w: &mut IndexWriter, report: &mut IndexReport, id: usize, tc: &TiledCell| {
        oversize[id] = !write_tiled(
            w,
            report,
            &hier.names[id],
            id,
            tc,
            tile_all,
            &mut tile_count,
            cancel,
            progressive,
        )?;
        Ok::<(), IndexError>(())
    };
    if gzip {
        let cells: Vec<(String, &scan::CellScan)> = jobs
            .iter()
            .map(|&i| (hier.names[i].clone(), &scanned.cells[i]))
            .collect();
        let tiled = {
            let ids = TextIds {
                strings: w.strings_ref(),
                numbers: &numbers,
            };
            tiling::tile_by_scan(&ctx, &ids, &params, &cells)?
        };
        for (&id, tc) in jobs.iter().zip(tiled) {
            write(&mut w, report, id, &tc)?;
        }
    } else {
        let batch_size = if in_flight < workers {
            in_flight
        } else {
            workers * 4
        };
        for batch in jobs.chunks(batch_size.max(1)) {
            check_cancel(cancel)?;
            let tiled = {
                let ids = TextIds {
                    strings: w.strings_ref(),
                    numbers: &numbers,
                };
                pool.install(|| {
                    batch
                        .par_iter()
                        .map(|&id| {
                            tiling::tile_cell(
                                &ctx,
                                &ids,
                                &params,
                                id,
                                &hier.names[id],
                                &scanned.cells[id],
                            )
                        })
                        .collect::<Result<Vec<_>>>()
                })?
            };
            // Each cell's tile files go as soon as it is written.
            for (&id, tc) in batch.iter().zip(tiled) {
                write(&mut w, report, id, &tc)?;
            }
            done += batch.len() as u64;
            progress(Progress {
                phase: Phase::Tiles,
                done,
                total: jobs.len() as u64,
            });
        }
    }
    report.tiles = tile_count;
    progress(Progress {
        phase: Phase::Tiles,
        done: jobs.len() as u64,
        total: jobs.len() as u64,
    });
    laps.lap(Phase::Tiles);

    // Publish.
    progress(Progress {
        phase: Phase::Publish,
        done: 0,
        total: 1,
    });
    check_cancel(cancel)?;
    // Only the numbers a reader of the source will look up: those of the cells it reads whole.
    let mut read_numbers: HashSet<u64> = HashSet::new();
    for (c, &over) in scanned.cells.iter().zip(&oversize) {
        if over || !qualify.tiles(c.shape_records, c.text_records, c.tile_raw_bytes) {
            read_numbers.extend(c.text_numbers.iter().copied());
        }
    }
    let mut text_table: Vec<(u64, u32)> = numbers
        .iter()
        .filter(|(n, _)| read_numbers.contains(n))
        .map(|(&n, &id)| (n, id))
        .collect();
    text_table.sort_unstable();
    w.set_text_table(&text_table);
    w.set_tops(&hier.tops);
    let mut by_name: Vec<u32> = (0..total_cells as u32).collect();
    by_name.sort_by(|&a, &b| hier.names[a as usize].cmp(&hier.names[b as usize]));
    w.set_cells_by_name(&by_name);
    w.set_meta(&format!(
        "tool={TOOL_VERSION}\nthreads={workers}\nmemory_budget={}\ntile_threshold_shapes={}\n\
         tile_threshold_bytes={}\nleaf_target_shapes={}\nleaf_target_raw_bytes={}\n\
         max_tile_levels={}\n",
        opts.memory_budget,
        opts.tile_threshold_shapes,
        opts.tile_threshold_bytes,
        opts.leaf_target_shapes.max(MIN_LEAF_TARGET),
        opts.leaf_target_raw_bytes.max(MIN_LEAF_RAW),
        opts.max_tile_levels.min(31)
    ));
    let (len1, mtime1) = source_stat(source)?;
    if (len1, mtime1) != (len0, mtime0) {
        return Err(IndexError::Stale {
            reason: "source changed during build",
        });
    }
    report.cells = total_cells as u32;
    report.ghost_count = (total_cells - hier.defined) as u32;
    report.ghost_cells = hier.names[hier.defined..]
        .iter()
        .take(20)
        .cloned()
        .collect();
    // The cells a reader reads from the source, not from tiles: those too small to tile and
    // those a record too big for a part left untiled.
    let untiled: Vec<&scan::CellScan> = scanned
        .cells
        .iter()
        .zip(&oversize)
        .filter(|&(c, &over)| {
            over || !qualify.tiles(c.shape_records, c.text_records, c.tile_raw_bytes)
        })
        .map(|(c, _)| c)
        .collect();
    let fields = HeaderFields {
        source_kind: src.kind(),
        strict: strict.unwrap_or(false),
        cblock: scanned.cblock,
        gzip,
        tile_all,
        source_len: len0,
        source_mtime_ns: mtime0,
        source_hash: scanned.hash,
        meters_per_dbu: scanned.meters_per_dbu,
        user_units_per_dbu: scanned.user_units_per_dbu,
        tool_version: TOOL_VERSION.to_string(),
        build_unix_secs: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs()),
        untiled_record_decoded: untiled
            .iter()
            .map(|c| c.max_record_decoded)
            .max()
            .unwrap_or(0),
        untiled_cell_decoded: untiled.iter().map(|c| c.decoded_total).max().unwrap_or(0),
    };
    // Publishing interns the tool version into the strings; do it here so the count includes it.
    w.strings().intern(&fields.tool_version);
    report.tables_bytes = w.table_bytes();
    report.table_memory_bytes = tables.peak();
    report.source_scans = u32::try_from(src.read_counts().sequential_scans).unwrap_or(u32::MAX);
    report.set_ratios();
    let before_publish = meter.peak();
    let at_publish = meter.restart_peak();
    if let Some(o) = progressive {
        tell_publishing(o);
    }
    report.index_bytes = w.publish(&fields, temp)?;
    let during_publish = meter.peak();
    report.work_peak_bytes = before_publish.max(during_publish);
    report.publish_extra_bytes = during_publish.saturating_sub(at_publish);
    laps.lap(Phase::Publish);
    progress(Progress {
        phase: Phase::Publish,
        done: 1,
        total: 1,
    });
    report.phase_ms = laps.out;
    Ok(())
}

/// Appends a tiled cell's tiles and marks its record. `false` when a record was too big for a
/// part and the cell is left untiled, read from the source.
#[allow(clippy::too_many_arguments)]
fn write_tiled(
    w: &mut IndexWriter,
    report: &mut IndexReport,
    name: &str,
    id: usize,
    tc: &TiledCell,
    forced: bool,
    tile_count: &mut u64,
    cancel: Option<&CancelFlag>,
    watcher: Option<&dyn BuildObserver>,
) -> Result<bool> {
    report.tiling_peak_bytes = report.tiling_peak_bytes.max(tc.peak_bytes);
    if tc.oversize {
        if forced {
            return Err(IndexError::BudgetExceeded {
                what: "a shape is too large for a tile; a gzip input is always tiled, so un-gzip it",
            });
        }
        report.untiled_oversize_cells.push(name.to_string());
        return Ok(false);
    }
    let first = *tile_count;
    // What the observer is told of the cell, kept only when there is one.
    let mut written = watcher.map(|_| WrittenParts::default());
    let mut reader = tc.data.reader()?;
    let mut cov_reader = tc.cov.reader()?;
    for p in &tc.parts {
        check_cancel(cancel)?;
        let data = reader.read(p.offset, p.len)?;
        let coverage = if p.coverage_len > 0 {
            Some(cov_reader.read(p.coverage_offset, p.coverage_len)?)
        } else {
            None
        };
        let fine = if p.fine_len > 0 {
            Some(cov_reader.read(p.fine_offset, p.fine_len)?)
        } else {
            None
        };
        let sums: Vec<TileSummaryRecord> = p
            .summaries
            .iter()
            .map(|s| TileSummaryRecord {
                layer: U64::new(s.key.layer),
                datatype: U64::new(s.key.datatype),
                count: U64::new(s.count),
                area: U64::new(s.area),
            })
            .collect();
        let (tile_at, coverage_at) = w.tile_offsets();
        let (summary_first, summary_count) = w.push_summaries(&sums);
        let record = TileRecord {
            level: p.key.0,
            footprint_kib: TileRecord::footprint_kib_of(p.footprint),
            tx: U32::new(p.key.2),
            ty: U32::new(p.key.1),
            part: U32::new(p.part),
            data_offset: U64::new(0),
            data_len: U32::new(0),
            raw_len: U32::new(p.raw_len),
            crc32: U32::new(p.crc32),
            shape_count: U32::new(p.shapes),
            summary_first: U64::new(summary_first),
            summary_count: U32::new(summary_count),
            text_count: U32::new(p.texts),
        };
        w.push_tile_with_coverage(
            record,
            &data,
            coverage.as_deref().map(|c| (c, p.coverage_crc32)),
            fine.as_deref().map(|c| (c, p.fine_crc32)),
        );
        if let Some(parts) = written.as_mut() {
            parts.add(
                record,
                (tile_at, data.len()),
                &sums,
                coverage
                    .as_deref()
                    .map(|c| (coverage_at, c.len(), p.coverage_crc32)),
            );
        }
        report.tile_bytes += data.len() as u64;
        *tile_count += 1;
    }
    report.tiled_cells += 1;
    let count = *tile_count - first;
    w.patch_cell(id as u32, |c| {
        c.flags = U32::new(c.flags.get() | CELL_TILED);
        c.tile_root_x = I64::new(tc.root.x);
        c.tile_root_y = I64::new(tc.root.y);
        c.tile_log2_side = tc.log2_side;
        c.tile_leaf_level = tc.leaf_level;
        c.tile_first = U64::new(first);
        c.tile_count = U32::new(count as u32);
    });
    if let (Some(observer), Some(parts)) = (watcher, written.as_ref()) {
        // The files are flushed so that a reader sees every part; a failure to flush is the
        // writer's to report, as it would be at publish.
        let (section, coverage_section) = w.flush_tile_files()?;
        let tiles = WrittenTiles {
            section: &section,
            records: &parts.records,
            summaries: &parts.summaries,
            coverage: &parts.coverage,
            coverage_section: &coverage_section,
            root: tc.root,
            log2_side: tc.log2_side,
            leaf_level: tc.leaf_level,
        };
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            observer.tiles_written(name, &tiles);
        }));
    }
    Ok(true)
}

/// A tiled cell's directory entries as an observer is given them (see `WrittenTiles`). A copy
/// held while the cell is written, proportional to its tile count and charged to nothing (the
/// writer streams its own directory to disk): a transient outside the budget, so that whether
/// a build is refused does not depend on an observer.
#[derive(Default)]
struct WrittenParts {
    records: Vec<TileRecord>,
    summaries: Vec<TileSummaryRecord>,
    coverage: Vec<(u64, u32, u32)>,
}

impl WrittenParts {
    /// Adds a part: its record, where its data was stored and how long it is, its summaries, and
    /// where its coverage grids were stored (with their length and CRC32) if it has any.
    fn add(
        &mut self,
        mut record: TileRecord,
        (data_at, data_len): (u64, usize),
        sums: &[TileSummaryRecord],
        coverage: Option<(u64, usize, u32)>,
    ) {
        record.data_offset = U64::new(data_at);
        record.data_len = U32::new(u32::try_from(data_len).unwrap_or(u32::MAX));
        record.summary_first = U64::new(self.summaries.len() as u64);
        self.summaries.extend_from_slice(sums);
        self.records.push(record);
        self.coverage.push(match coverage {
            Some((at, len, crc)) => (at, u32::try_from(len).unwrap_or(u32::MAX), crc),
            None => (0, 0, 0),
        });
    }
}

/// Tells the observer its section files are about to move or go. An observer that panics is not
/// allowed to take the build with it.
fn tell_publishing(observer: &dyn BuildObserver) {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| observer.publishing()));
}

/// Builds into a temporary file beside the index and renames it into place; the caller holds
/// the lock.
fn build_locked(
    source: &Path,
    lock: &IndexLock,
    index_path: &Path,
    opts: &IndexOptions,
    progress: &mut dyn FnMut(Progress),
    observer: &dyn BuildObserver,
    mut report: IndexReport,
) -> Result<IndexReport> {
    let temp = lock.temp_path();
    let work = WorkDir::create(&temp)?;
    let built = build_to(
        source,
        &temp,
        &work.0,
        opts,
        progress,
        observer,
        &mut report,
    );
    // Whoever holds a handle to a section file lets go of it before the files are deleted, so the
    // disk of a failed or cancelled build is free at once.
    if built.is_err() && observer.wants_progressive() {
        tell_publishing(observer);
    }
    drop(work);
    match built {
        Ok(()) => {
            crate::reader::clear_verified(index_path);
            if let Err(e) = lock.publish(&temp) {
                let _ = fs::remove_file(&temp);
                return Err(e.into());
            }
            Ok(report)
        }
        Err(e) => {
            let _ = fs::remove_file(&temp);
            Err(e)
        }
    }
}

/// Fails before any lock file is made when `source` is not a readable regular file.
fn check_source(source: &Path) -> Result<()> {
    if !fs::metadata(source)?.is_file() {
        return Err(IndexError::Io(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} is not a regular file", source.display()),
        )));
    }
    Ok(())
}

/// Refuses, before any lock file is made, to build over a file at `index_path` that is not an
/// index: a path that names a layout, a list or anything else by mistake must not lose that file.
/// A file counts as an index when it starts with the six bytes `RCTIDX` that every version of
/// the format starts with, so an index of another version or a damaged one is rebuilt; an empty
/// file holds nothing to lose and is built over too.
fn refuse_other_file(index_path: &Path) -> Result<()> {
    use std::io::Read;
    let regular = match fs::metadata(index_path) {
        Ok(m) => m.is_file(),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    let mut head = Vec::with_capacity(INDEX_SIGNATURE.len());
    if regular {
        fs::File::open(index_path)?
            .take(INDEX_SIGNATURE.len() as u64)
            .read_to_end(&mut head)?;
    }
    if regular && (head.is_empty() || head == INDEX_SIGNATURE) {
        return Ok(());
    }
    Err(IndexError::InvalidSetting(format!(
        "{} is there and is not an index, so no index is built over it; remove it or name \
         another index path",
        index_path.display()
    )))
}

/// The bytes every version of the index format starts with: [`MAGIC`] without its revision.
pub(crate) const INDEX_SIGNATURE: &[u8] = b"RCTIDX";

/// Takes the lock on `index_path`, waiting for it if another process has it: the observer is told
/// when the wait begins and ends, a warning is kept, and `opts.cancel` ends the wait. A file at
/// `index_path` that is not an index is refused first.
fn take_lock(
    index_path: &Path,
    opts: &IndexOptions,
    observer: &dyn BuildObserver,
    warnings: &mut Vec<String>,
) -> Result<IndexLock> {
    refuse_other_file(index_path)?;
    IndexLock::acquire_cancellable(index_path, opts.cancel.as_ref(), &mut |waiting| {
        if waiting {
            warnings.push(format!(
                "waited for another process building {}",
                index_path.display()
            ));
        }
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            observer.waiting_for_lock(waiting);
        }));
    })
}

/// Builds the index for `source` at `index_path`, whether or not one is there.
pub fn build_index(
    source: &Path,
    index_path: &Path,
    opts: &IndexOptions,
    progress: &mut dyn FnMut(Progress),
) -> Result<IndexReport> {
    check_source(source)?;
    let mut warnings = Vec::new();
    let lock = take_lock(index_path, opts, &NoObserver, &mut warnings)?;
    lock.sweep_stale_temps();
    let reason = if index_path.exists() {
        BuildReason::Forced
    } else {
        BuildReason::Missing
    };
    let mut report = IndexReport::new(index_path, true, reason);
    report.warnings = warnings;
    build_locked(
        source,
        &lock,
        index_path,
        opts,
        progress,
        &NoObserver,
        report,
    )
}

fn reason_of(f: &Freshness) -> BuildReason {
    match f {
        Freshness::Fresh => BuildReason::Fresh,
        Freshness::Missing => BuildReason::Missing,
        Freshness::Stale(_) => BuildReason::Stale,
        Freshness::Corrupt(_) => BuildReason::Corrupt,
        Freshness::WrongVersion(_) => BuildReason::WrongVersion,
    }
}

/// What a fresh index says about itself, as a report.
fn describe(idx: &Index, path: &Path) -> Result<IndexReport> {
    let mut r = IndexReport::new(path, false, BuildReason::Fresh);
    let h = idx.header();
    r.source_bytes = idx.source_bytes().len() as u64;
    r.index_bytes = fs::metadata(path)?.len();
    r.cells = idx.cell_count();
    r.strict = (h.kind == SourceKind::Oasis).then_some(h.strict);
    r.cblock = h.cblock;
    r.gzip = h.gzip;
    for id in idx.cells() {
        let c = idx.cell(id)?;
        r.instances += c.instance_count;
        if c.ghost {
            r.ghost_count += 1;
            if r.ghost_cells.len() < 20 {
                r.ghost_cells.push(c.name.to_string());
            }
        }
        if c.tiled {
            r.tiled_cells += 1;
        }
        let tiles = idx.tiles(id)?;
        r.tiles += tiles.len() as u64;
        r.tile_bytes += tiles
            .iter()
            .map(|t| u64::from(t.data_len.get()))
            .sum::<u64>();
    }
    r.tables_bytes = [
        section::CELLS,
        section::LAYER_COUNTS,
        section::LAYERS,
        section::STRINGS,
        section::TEXT_TABLE,
        section::LAYER_NAMES,
    ]
    .iter()
    .map(|&kind| idx.section_len(kind))
    .sum();
    r.set_ratios();
    Ok(r)
}

/// Opens the index for `source`, building it first when it is missing, stale, damaged or of
/// another version, or when `opts.force` is set.
pub fn open_or_build(
    source: &Path,
    override_path: Option<&Path>,
    opts: &IndexOptions,
    progress: &mut dyn FnMut(Progress),
) -> Result<(Index, IndexReport)> {
    open_or_build_observed(source, override_path, opts, progress, &NoObserver)
}

/// [`open_or_build`], telling `observer` what the build finds as it finds it (see
/// [`crate::observe`]). A fresh index is opened with no call to the observer. The observer has no
/// say in the index: it is the same bytes with or without one.
pub fn open_or_build_observed(
    source: &Path,
    override_path: Option<&Path>,
    opts: &IndexOptions,
    progress: &mut dyn FnMut(Progress),
    observer: &dyn BuildObserver,
) -> Result<(Index, IndexReport)> {
    check_source(source)?;
    let (path, found) = locate(source, override_path)?;
    let fresh = |idx: Index, path: &Path| -> Result<(Index, IndexReport)> {
        let report = describe(&idx, path)?;
        Ok((idx, report))
    };
    // The index is opened once on the way in: opening one whose source was touched hashes the
    // source, and does it at every open when the directory is read-only.
    if !opts.force {
        let opened = match found {
            Some(idx) => Some(idx),
            None => check_open(&path, source).1,
        };
        if let Some(idx) = opened {
            return fresh(idx, &path);
        }
    }
    let mut warnings = Vec::new();
    let lock = take_lock(&path, opts, observer, &mut warnings)?;
    let (state, opened) = check_open(&path, source);
    if let (false, Some(idx)) = (opts.force, opened) {
        let (idx, mut report) = fresh(idx, &path)?;
        report.warnings = warnings;
        return Ok((idx, report));
    }
    if let Freshness::Corrupt(why) = &state {
        warnings.push(format!(
            "index {} is unusable ({why}); rebuilding",
            path.display()
        ));
    }
    lock.sweep_stale_temps();
    let reason = if opts.force {
        BuildReason::Forced
    } else {
        reason_of(&state)
    };
    let mut report = IndexReport::new(&path, true, reason);
    report.warnings = warnings;
    let report = build_locked(source, &lock, &path, opts, progress, observer, report)?;
    let idx = Index::open(&path, source)?;
    Ok((idx, report))
}
