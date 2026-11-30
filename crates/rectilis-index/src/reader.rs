// SPDX-License-Identifier: MIT OR Apache-2.0
//! Opens an index file and validates it before anything is read from it: the header, the section
//! table, every record that points at another section, and the source's freshness. After that,
//! every access still range-checks what it follows.
use std::cell::Cell;
use std::fs::{self, File};
use std::ops::{Range, RangeInclusive};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rectilis_geom::{Point, Rect};
use zerocopy::little_endian::{U32, U64};
use zerocopy::{FromBytes, Immutable, KnownLayout};

use crate::blocks::DEFAULT_DECODE_BYTES;
use crate::blocks::MAX_BLOCK_RAW;
use crate::children;
use crate::error::IndexError;
use crate::format::*;
use crate::hash::{content_hash, source_stat};
use crate::iblocks::decode_instances_within;
use crate::layers::walk_run;
use crate::map::Mapped;
use crate::model::{CellId, Control, Instance, LayerKey};
use crate::properties::{CellProperties, FILE_PROPERTIES, Property};
use crate::rtree::{LEAF, Node, first_inconsistent_summary};
use crate::varint::ByteReader;
use crate::writer::CRC_AT_OPEN_LIMIT;

/// A level-31 grid has `2^31` tiles a side; one level deeper, index `u32::MAX` would reach the
/// value `loose_tile_bounds` clamps.
const MAX_TILE_LEVEL: u32 = 31;

/// A LAYERNAME record (§19) as the index keeps it. Bounds are inclusive; an open end is `u64::MAX`.
/// For a text record, `layers` and `datatypes` are the textlayer and texttype ranges.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LayerNameEntry {
    /// The name the record gives.
    pub name: String,
    /// The layer range it covers.
    pub layers: RangeInclusive<u64>,
    /// The datatype range it covers.
    pub datatypes: RangeInclusive<u64>,
    /// The record names text, so the ranges are textlayer and texttype ranges.
    pub text: bool,
}

type Bytes = Arc<dyn AsRef<[u8]> + Send + Sync>;

/// Slots in the per-kind tables: kind 0 is not used.
const KINDS: usize = section::LAST as usize + 1;

thread_local! {
    static HASHES: Cell<u64> = const { Cell::new(0) };
}

/// How many times freshness checks on this thread have hashed a source. Only for tests.
#[doc(hidden)]
pub fn hash_count() -> u64 {
    HASHES.with(Cell::get)
}

#[derive(Clone, Debug, PartialEq)]
/// What an index says about the source it was built from, and about the build.
pub struct HeaderInfo<'a> {
    /// Which format the source is in.
    pub kind: SourceKind,
    /// The source is a strict-mode OASIS file.
    pub strict: bool,
    /// The source holds at least one CBLOCK.
    pub cblock: bool,
    /// The source arrived gzip-wrapped.
    pub gzip: bool,
    /// Every cell was tiled, not only those the build chose.
    pub tile_all: bool,
    /// Metres per database unit: the physical size of one coordinate step.
    pub meters_per_dbu: f64,
    /// User units per database unit, as the source declares them.
    pub user_units_per_dbu: f64,
    /// The version of rectilis that built the index.
    pub tool_version: &'a str,
    /// When it was built, in seconds since the epoch.
    pub built_at: u64,
}

#[derive(Clone, Debug, PartialEq)]
/// What the index holds about one cell without reading any of its content.
pub struct CellInfo<'a> {
    /// The cell's id.
    pub id: CellId,
    /// Its name.
    pub name: &'a str,
    /// Its box, where the build knew one.
    pub bbox: Option<Rect>,
    /// Where its bytes are in the source.
    pub source_range: Range<u64>,
    /// How many shape records its own definition holds.
    pub shape_records: u64,
    /// How many text records it holds.
    pub text_records: u64,
    /// How many placements it holds, repetitions counted.
    pub instance_count: u64,
    /// Its shapes are tiled, so a window of it can be read without the whole cell.
    pub tiled: bool,
    /// It is placed somewhere but never defined, so it holds nothing.
    pub ghost: bool,
    /// How far the hierarchy goes below it.
    pub depth_below: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// How much of one layer a cell holds, from the stored counts rather than from a read.
pub struct LayerCount {
    /// Which layer.
    pub key: LayerKey,
    /// The count is of texts rather than shapes.
    pub text: bool,
    /// How many records the cell's own definition holds.
    pub records: u64,
    /// How many that is once every repetition is expanded.
    pub expanded: u64,
}

/// Where the strings live inside the `Strings` section.
#[derive(Clone, Default)]
struct StringTable {
    count: u32,
    offsets: Range<usize>,
    data: Range<usize>,
}

/// An index opened for reading: the file mapped, its tables held, and every query that
/// reads it.
pub struct Index {
    index: Bytes,
    source: Bytes,
    path: PathBuf,
    source_path: PathBuf,
    kind: SourceKind,
    flags: u8,
    meters_per_dbu: f64,
    user_units_per_dbu: f64,
    tool_version: u32,
    built_at: u64,
    source_len: u64,
    /// Byte range of each section, by kind.
    secs: [Range<usize>; KINDS],
    strings: StringTable,
    cell_count: u32,
    /// Where each cell's run starts in the child counts' run bytes, then where they end (cells + 1
    /// values), and where the runs start in the section.
    child_offsets: Vec<u64>,
    child_runs_at: usize,
    /// For each cell, the index of its first record in `NodeSummaries`: trees of one node have
    /// none, so this is the running count of nodes in the multi-node trees before it.
    summary_base: Vec<u64>,
    needs: DecodeNeeds,
    /// For each cell, the most a walk from it holds of instance blocks at once; see `held_chain`.
    held: Vec<u64>,
}

/// What decoding the index's blocks takes, as the writer recorded it (the reader charges the
/// real thing whatever these say), taken from the tile and instance block directories when the
/// index is opened.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DecodeNeeds {
    /// The most decoding one tile part takes: its raw bytes and what its biggest record decodes to.
    pub max_part_footprint: u64,
    /// The most one record of any tile part decodes to.
    pub max_record_decoded: u64,
    /// The most decoding one instance block takes: its raw bytes and what it decodes to.
    pub max_block_footprint: u64,
    /// What all the instance blocks decode to together: the most a walk can hold of them.
    pub total_block_decoded: u64,
    /// The most a walk holds of instance blocks at once: down the deepest chain of cells, the
    /// biggest block of each (one block of a cell is held at a time). Never more than
    /// `total_block_decoded`. A walk from one cell holds [`Index::held_chain`] of it.
    pub max_held_chain: u64,
    /// What the biggest record of a cell read from the source (one that is not tiled) decodes to.
    pub untiled_record_decoded: u64,
    /// What the biggest such cell decodes to altogether.
    pub untiled_cell_decoded: u64,
}

const _: () = {
    const fn send_sync<T: Send + Sync>() {}
    send_sync::<Index>();
};

/// The directories `validate_cell_entries` reads, with the lengths of the data sections they
/// point into.
struct Directories<'a> {
    blocks: &'a [InstanceBlockRecord],
    block_data: usize,
    nodes: &'a [Node],
    summaries: &'a [NodeSummaryRecord],
    tiles: &'a [TileRecord],
    sums: &'a [TileSummaryRecord],
    tile_data: usize,
}

/// An index with fewer block and tile directory entries than this is validated on one thread:
/// the cores cost more to start than they save.
const PARALLEL_VALIDATE_MIN: usize = 1 << 12;

fn corrupt(what: &'static str, offset: u64) -> IndexError {
    IndexError::Corrupt { what, offset }
}

fn fits(first: u64, count: u64, total: usize) -> bool {
    first.checked_add(count).is_some_and(|e| e <= total as u64)
}

/// Record size by section kind; 0 for byte sections.
fn record_size(kind: u32) -> usize {
    use std::mem::size_of;
    match kind {
        section::CELLS => size_of::<CellRecord>(),
        section::LAYERS => size_of::<LayerKeyRecord>(),
        section::INSTANCE_BLOCK_DIR => size_of::<InstanceBlockRecord>(),
        section::INSTANCE_TREES => size_of::<Node>(),
        section::TILE_DIR => size_of::<TileRecord>(),
        section::TILE_SUMMARIES => size_of::<TileSummaryRecord>(),
        section::TEXT_TABLE => size_of::<TextTableRecord>(),
        section::LAYER_NAMES => size_of::<LayerNameRecord>(),
        section::PROPERTY_DIR => size_of::<PropertyDirRecord>(),
        section::NODE_SUMMARIES => size_of::<NodeSummaryRecord>(),
        section::TOPS | section::CELLS_BY_NAME => size_of::<U32>(),
        _ => 0,
    }
}

/// A tile's record, its entry in a coverage directory and the blob that entry points at.
type CoverageBlob<'a> = (&'a TileRecord, &'a CoverageRecord, &'a [u8]);

impl Index {
    /// Maps both files and opens them. A `<index>.verified` file beside the index stands in for
    /// hashing the source again after a touch; see `from_bytes`.
    pub fn open(index_path: &Path, source_path: &Path) -> Result<Index, IndexError> {
        let index = Mapped::open(index_path)?;
        let (len, mtime) = source_stat(source_path)?;
        let source = Mapped::open(source_path)?;
        let built = Header::ref_from_prefix(index.bytes())
            .ok()
            .map(|(h, _)| h.build_unix_secs.get());
        let verified = match (read_verified(index_path), built) {
            (Some((build, l, m)), Some(b)) if build == b => Some((l, m)),
            _ => None,
        };
        let (mut idx, hashed) =
            Index::from_bytes(Arc::new(index), Arc::new(source), len, mtime, verified)?;
        if hashed {
            write_verified(index_path, idx.built_at, len, mtime);
        }
        idx.path = index_path.to_owned();
        idx.source_path = fs::canonicalize(source_path)?;
        Ok(idx)
    }

    /// Validates `index` and checks it against `source`. A different `source_len` is `Stale`; so
    /// is a different content hash, but the hash is only computed when the modification time is
    /// neither the header's nor the one in `verified` (`(length, mtime)` of an earlier check that
    /// hashed). The returned flag says whether this call hashed.
    pub fn from_bytes(
        index: Bytes,
        source: Bytes,
        source_len: u64,
        source_mtime_ns: u64,
        verified: Option<(u64, u64)>,
    ) -> Result<(Index, bool), IndexError> {
        let mut idx = Index::parse(index, source)?;
        idx.validate()?;
        idx.held = idx.chain_bounds();
        idx.needs.max_held_chain = idx.held.iter().copied().max().unwrap_or(0);
        if idx.source_len != source_len || idx.source_bytes().len() as u64 != source_len {
            return Err(IndexError::Stale { reason: "length" });
        }
        let (_, header_mtime) = idx.header_stat();
        let known = source_mtime_ns != 0
            && (source_mtime_ns == header_mtime || verified == Some((source_len, source_mtime_ns)));
        if known {
            return Ok((idx, false));
        }
        HASHES.with(|c| c.set(c.get() + 1));
        if content_hash(idx.source_bytes()) != idx.header_hash() {
            return Err(IndexError::Stale { reason: "content" });
        }
        Ok((idx, true))
    }

    fn bytes(&self) -> &[u8] {
        AsRef::<[u8]>::as_ref(&*self.index)
    }

    fn header_raw(&self) -> Option<&Header> {
        Header::ref_from_prefix(self.bytes()).ok().map(|(h, _)| h)
    }

    fn header_stat(&self) -> (u64, u64) {
        self.header_raw()
            .map_or((0, 0), |h| (h.source_len.get(), h.source_mtime_ns.get()))
    }

    fn header_hash(&self) -> [u8; 16] {
        self.header_raw().map_or([0; 16], |h| h.source_hash)
    }

    /// The header and section table; fills everything `validate` and the accessors rely on.
    fn parse(index: Bytes, source: Bytes) -> Result<Index, IndexError> {
        let bytes = AsRef::<[u8]>::as_ref(&*index);
        if bytes.len() < 12 {
            return Err(corrupt("file shorter than its header", 0));
        }
        if bytes[..8] != MAGIC {
            return Err(corrupt("bad magic", 0));
        }
        let version = u32::from_le_bytes(bytes[8..12].try_into().expect("4 bytes"));
        if version != FORMAT_VERSION {
            return Err(IndexError::FormatVersion { found: version });
        }
        let Ok((h, _)) = Header::read_from_prefix(bytes) else {
            return Err(corrupt("file shorter than its header", 0));
        };
        let crc_at = std::mem::offset_of!(Header, header_crc32);
        if crc32fast::hash(&bytes[..crc_at]) != h.header_crc32.get() {
            return Err(corrupt("header checksum mismatch", crc_at as u64));
        }
        if h.header_len.get() != HEADER_LEN {
            return Err(corrupt("unexpected header length", 12));
        }
        let kind = SourceKind::from_u8(h.source_kind).ok_or(corrupt("unknown source kind", 24))?;
        let known_flags = SOURCE_STRICT | SOURCE_CBLOCK | SOURCE_GZIP | SOURCE_TILE_ALL;
        if h.source_flags & !known_flags != 0 {
            return Err(corrupt("unknown source flags", 25));
        }
        if !(h.meters_per_dbu.get().is_finite() && h.user_units_per_dbu.get().is_finite()) {
            return Err(corrupt("non-finite unit scale", 56));
        }

        let entry_size = std::mem::size_of::<SectionEntry>() as u64;
        let table_at = h.section_table_offset.get();
        let count = u64::from(h.section_count.get());
        let table_end = count
            .checked_mul(entry_size)
            .and_then(|n| n.checked_add(table_at))
            .filter(|&e| e <= bytes.len() as u64 && table_at >= u64::from(HEADER_LEN))
            .ok_or(corrupt("section table outside the file", table_at))?;
        let table = &bytes[table_at as usize..table_end as usize];
        let entries = <[SectionEntry]>::ref_from_bytes(table)
            .map_err(|_| corrupt("section table misaligned", table_at))?;

        let mut secs: [Range<usize>; KINDS] = std::array::from_fn(|_| 0..0);
        let mut seen = [false; KINDS];
        for (i, e) in entries.iter().enumerate() {
            let at = table_at + i as u64 * entry_size;
            let k = e.kind.get();
            let (offset, len) = (e.offset.get(), e.len.get());
            if e.pad.get() != 0 || e.flags.get() & !SECTION_CHECK_CRC != 0 {
                return Err(corrupt("section table entry has unknown flags", at));
            }
            if offset % SECTION_ALIGN != 0 {
                return Err(corrupt("section not 8-byte aligned", at));
            }
            let end = offset
                .checked_add(len)
                .filter(|&end| end <= bytes.len() as u64 && offset >= table_end)
                .ok_or(corrupt("section outside the file", at))?;
            if !(1..=section::LAST).contains(&k) {
                continue; // a kind this version does not know is skipped
            }
            if std::mem::replace(&mut seen[k as usize], true) {
                return Err(corrupt("section listed twice", at));
            }
            let rs = record_size(k);
            if rs != 0 && len % rs as u64 != 0 {
                return Err(corrupt(
                    "section length is not a whole number of records",
                    at,
                ));
            }
            let range = offset as usize..end as usize;
            if e.flags.get() & SECTION_CHECK_CRC != 0
                && crc32fast::hash(&bytes[range.clone()]) != e.crc32.get()
            {
                return Err(corrupt("section checksum mismatch", offset));
            }
            secs[k as usize] = range;
        }
        if seen[1..].iter().any(|&s| !s) {
            return Err(corrupt("a required section is missing", table_at));
        }

        let cell_count =
            u32::try_from(secs[section::CELLS as usize].len() / record_size(section::CELLS))
                .map_err(|_| corrupt("too many cells", 0))?;
        let mut idx = Index {
            index,
            source,
            path: PathBuf::new(),
            source_path: PathBuf::new(),
            kind,
            flags: h.source_flags,
            meters_per_dbu: h.meters_per_dbu.get(),
            user_units_per_dbu: h.user_units_per_dbu.get(),
            tool_version: h.tool_version.get(),
            built_at: h.build_unix_secs.get(),
            source_len: h.source_len.get(),
            secs,
            strings: StringTable::default(),
            cell_count,
            child_offsets: Vec::new(),
            child_runs_at: 0,
            summary_base: Vec::new(),
            needs: DecodeNeeds::default(),
            held: Vec::new(),
        };
        idx.strings = idx.parse_strings()?;
        (idx.child_offsets, idx.child_runs_at) = idx.parse_child_lengths()?;
        let mut next = 0u64;
        idx.summary_base = idx
            .recs::<CellRecord>(section::CELLS)
            .iter()
            .map(|c| {
                let at = next;
                let nodes = u64::from(c.tree_count.get());
                if nodes > 1 {
                    next = next.saturating_add(nodes);
                }
                at
            })
            .collect();
        idx.summary_base.push(next);
        idx.needs = idx.decode_needs_of_directories();
        Ok(idx)
    }

    fn decode_needs_of_directories(&self) -> DecodeNeeds {
        let mut n = DecodeNeeds::default();
        if let Some(h) = self.header_raw() {
            n.untiled_record_decoded = h.untiled_record_decoded.get();
            n.untiled_cell_decoded = h.untiled_cell_decoded.get();
        }
        for t in self.recs::<TileRecord>(section::TILE_DIR) {
            let fp = t.footprint();
            n.max_part_footprint = n.max_part_footprint.max(fp);
            n.max_record_decoded = n
                .max_record_decoded
                .max(fp.saturating_sub(u64::from(t.raw_len.get())));
        }
        // The biggest footprint and the saturating total, which do not depend on the order the
        // directory is read in, so a big one is read on all the cores.
        let scan = |blocks: &[InstanceBlockRecord]| {
            blocks.iter().fold((0u64, 0u64), |(most, total), b| {
                let decoded = u64::from(b.decoded.get());
                (
                    most.max(u64::from(b.raw_len.get()) + decoded),
                    total.saturating_add(decoded),
                )
            })
        };
        let blocks = self.recs::<InstanceBlockRecord>(section::INSTANCE_BLOCK_DIR);
        let (most, total) = if blocks.len() < PARALLEL_VALIDATE_MIN {
            scan(blocks)
        } else {
            use rayon::prelude::*;
            blocks
                .par_chunks(1 << 14)
                .map(scan)
                .reduce(|| (0, 0), |a, b| (a.0.max(b.0), a.1.saturating_add(b.1)))
        };
        n.max_block_footprint = most;
        n.total_block_decoded = total;
        n
    }

    /// The most instance blocks a walk from each cell holds at once, from the cells' blocks and
    /// children (which `validate` has checked go strictly down): a cell's biggest block plus the
    /// most of any child's, built bottom-up, never more than `total_block_decoded`. Every cell
    /// gets `total_block_decoded` if the children cannot be read.
    fn chain_bounds(&self) -> Vec<u64> {
        let total = self.needs.total_block_decoded;
        let cells = self.recs::<CellRecord>(section::CELLS);
        let dir = self.recs::<InstanceBlockRecord>(section::INSTANCE_BLOCK_DIR);
        let mut order: Vec<u32> = (0..cells.len() as u32).collect();
        order.sort_by_key(|&i| cells[i as usize].depth_below.get());
        let mut held = vec![0u64; cells.len()];
        for i in order {
            let c = &cells[i as usize];
            let first = c.block_first.get() as usize;
            let block = dir
                .get(first..first + c.block_count.get() as usize)
                .unwrap_or(&[])
                .iter()
                .map(|b| u64::from(b.decoded.get()))
                .max()
                .unwrap_or(0);
            let Ok(children) = self.child_counts(CellId(i)) else {
                return vec![total; cells.len()];
            };
            let below = children
                .iter()
                .map(|&(ch, _)| held[ch.0 as usize])
                .max()
                .unwrap_or(0);
            held[i as usize] = block.saturating_add(below).min(total);
        }
        held
    }

    /// The most a walk from `cell` holds of instance blocks at once: down its deepest chain of
    /// cells, the biggest block of each. `max_held_chain` of [`DecodeNeeds`] is the most over
    /// every cell; a query of one top cell needs only this. 0 for a cell the index does not have.
    pub fn held_chain(&self, cell: CellId) -> u64 {
        self.held.get(cell.0 as usize).copied().unwrap_or(0)
    }

    /// What decoding this index's blocks takes; see [`DecodeNeeds`].
    pub fn decode_needs(&self) -> DecodeNeeds {
        self.needs
    }

    /// The child counts' run lengths (one varint per cell) as offsets, and where the runs start.
    /// They must add up to the rest of the section.
    fn parse_child_lengths(&self) -> Result<(Vec<u64>, usize), IndexError> {
        let kind = section::CHILD_COUNTS;
        let at = self.sec_start(kind);
        let sec = self
            .bytes()
            .get(self.secs[kind as usize].clone())
            .unwrap_or(&[]);
        let cells = self.cell_count as usize;
        // Every length takes a byte, so a section shorter than the cell count cannot be honest.
        if sec.len() < cells {
            return Err(corrupt("child counts shorter than their lengths", at));
        }
        let mut r = ByteReader::new(sec);
        let mut offsets = Vec::with_capacity(cells + 1);
        let mut total = 0u64;
        offsets.push(0);
        for _ in 0..cells {
            total = total
                .checked_add(r.uvarint()?)
                .ok_or(corrupt("child count lengths overflow", at))?;
            offsets.push(total);
        }
        let runs_at = r.offset() as usize;
        if total != (sec.len() - runs_at) as u64 {
            return Err(corrupt("child count lengths do not match their runs", at));
        }
        Ok((offsets, runs_at))
    }

    fn parse_strings(&self) -> Result<StringTable, IndexError> {
        let range = self.secs[section::STRINGS as usize].clone();
        let at = range.start as u64;
        let s = &self.bytes()[range.clone()];
        let head: [u8; 8] = s
            .get(..8)
            .and_then(|b| b.try_into().ok())
            .ok_or(corrupt("string table missing", at))?;
        let count = u64::from_le_bytes(head);
        let offsets_len = count
            .checked_add(1)
            .and_then(|n| n.checked_mul(8))
            .filter(|&n| n <= (s.len() - 8) as u64)
            .ok_or(corrupt("string count exceeds its section", at))?;
        let count = u32::try_from(count).map_err(|_| corrupt("too many strings", at))?;
        let offsets = range.start + 8..range.start + 8 + offsets_len as usize;
        Ok(StringTable {
            count,
            data: offsets.end..range.end,
            offsets,
        })
    }

    fn recs<T: FromBytes + Immutable + KnownLayout>(&self, kind: u32) -> &[T] {
        self.bytes()
            .get(self.secs[kind as usize].clone())
            .and_then(|b| <[T]>::ref_from_bytes(b).ok())
            .unwrap_or(&[])
    }

    fn sec_start(&self, kind: u32) -> u64 {
        self.secs[kind as usize].start as u64
    }

    fn string_bytes(&self, id: u32) -> Result<&[u8], IndexError> {
        let t = &self.strings;
        if id >= t.count {
            return Err(corrupt("string id out of range", self.secs[1].start as u64));
        }
        let offs = self
            .bytes()
            .get(t.offsets.clone())
            .and_then(|b| <[U64]>::ref_from_bytes(b).ok())
            .unwrap_or(&[]);
        let data = self.bytes().get(t.data.clone()).unwrap_or(&[]);
        let (a, b) = (offs[id as usize].get(), offs[id as usize + 1].get());
        if a > b || b > data.len() as u64 {
            return Err(corrupt(
                "string offsets out of order",
                t.offsets.start as u64,
            ));
        }
        Ok(&data[a as usize..b as usize])
    }

    /// A string by id, or `Corrupt` when the bytes are not valid UTF-8.
    pub fn string(&self, id: u32) -> Result<&str, IndexError> {
        std::str::from_utf8(self.string_bytes(id)?)
            .map_err(|_| corrupt("string is not UTF-8", self.strings.data.start as u64))
    }

    /// Everything the accessors take on trust: ids, ranges, tile fields and orderings.
    fn validate(&self) -> Result<(), IndexError> {
        let strings_small = (self.secs[section::STRINGS as usize].len() as u64) < CRC_AT_OPEN_LIMIT;
        for id in 0..self.strings.count {
            if strings_small {
                self.string(id)?;
            } else {
                self.string_bytes(id)?;
            }
        }
        self.string(self.tool_version)?;
        if std::str::from_utf8(&self.bytes()[self.secs[section::META as usize].clone()]).is_err() {
            return Err(corrupt("meta is not UTF-8", self.sec_start(section::META)));
        }

        let cells = self.recs::<CellRecord>(section::CELLS);
        let property_data = self.secs[section::PROPERTY_DATA as usize].len();
        let mut last_owner = 0u32;
        for r in self.recs::<PropertyDirRecord>(section::PROPERTY_DIR) {
            let cell = r.cell.get();
            if cell < last_owner
                || (cell != FILE_PROPERTIES && cell as usize >= cells.len())
                || !fits(
                    r.data_offset.get(),
                    u64::from(r.data_len.get()),
                    property_data,
                )
                || r.pad.get() != 0
            {
                return Err(corrupt(
                    "bad property directory entry",
                    self.sec_start(section::PROPERTY_DIR),
                ));
            }
            last_owner = cell;
        }
        let layers = self.recs::<LayerKeyRecord>(section::LAYERS);
        let mut last_layer: Option<(u64, u64)> = None;
        for l in layers {
            let key = (l.layer.get(), l.datatype.get());
            if last_layer.is_some_and(|p| p >= key) {
                return Err(corrupt(
                    "layers not in ascending order",
                    self.sec_start(section::LAYERS),
                ));
            }
            last_layer = Some(key);
        }
        let layer_runs = self.layer_runs();
        let mut next_layer_byte = 0u64;
        let dir = self.recs::<InstanceBlockRecord>(section::INSTANCE_BLOCK_DIR);
        let block_data = self.secs[section::INSTANCE_BLOCK_DATA as usize].len();
        let nodes = self.recs::<Node>(section::INSTANCE_TREES);
        let summaries = self.recs::<NodeSummaryRecord>(section::NODE_SUMMARIES);
        if summaries.len() as u64 != self.summary_base.last().copied().unwrap_or(0) {
            return Err(corrupt(
                "node summaries do not match the instance trees",
                self.sec_start(section::NODE_SUMMARIES),
            ));
        }
        let tiles = self.recs::<TileRecord>(section::TILE_DIR);
        let sums = self.recs::<TileSummaryRecord>(section::TILE_SUMMARIES);
        let tile_data = self.secs[section::TILE_DATA as usize].len();

        let (mut next_block, mut next_tile, mut next_tree) = (0u64, 0u64, 0u64);
        for (i, c) in cells.iter().enumerate() {
            let at =
                self.sec_start(section::CELLS) + (i * std::mem::size_of::<CellRecord>()) as u64;
            self.string(c.name.get())?;
            let flags = c.flags.get();
            if flags & !(CELL_HAS_BBOX | CELL_TILED | CELL_GHOST) != 0 {
                return Err(corrupt("unknown cell flags", at));
            }
            if flags & CELL_HAS_BBOX != 0
                && (c.bbox_min_x.get() > c.bbox_max_x.get()
                    || c.bbox_min_y.get() > c.bbox_max_y.get())
            {
                return Err(corrupt("cell bounding box is inverted", at));
            }
            if c.source_start.get() > c.source_end.get() || c.source_end.get() > self.source_len {
                return Err(corrupt("cell source range outside the source", at));
            }
            if c.layer_count.get() > 0 {
                if c.layer_first.get() < next_layer_byte {
                    return Err(corrupt("cell layer counts overlap the previous cell's", at));
                }
                next_layer_byte = walk_run(
                    layer_runs,
                    c.layer_first.get(),
                    c.layer_count.get(),
                    layers.len(),
                    &mut |_| {},
                )
                .map_err(|e| match e {
                    IndexError::Corrupt { what, .. } => corrupt(what, at),
                    other => other,
                })?;
            } else if c.layer_first.get() > layer_runs.len() as u64 {
                return Err(corrupt("cell layer counts outside their section", at));
            }
            let (bf, bc) = (
                u64::from(c.block_first.get()),
                u64::from(c.block_count.get()),
            );
            if !fits(bf, bc, dir.len()) || c.ghost_block_count.get() > c.block_count.get() {
                return Err(corrupt("cell instance blocks outside their section", at));
            }
            if bc > 0 {
                if bf < next_block {
                    return Err(corrupt(
                        "cell instance blocks overlap the previous cell's",
                        at,
                    ));
                }
                next_block = bf + bc;
            }
            let (tf, tc) = (u64::from(c.tree_first.get()), u64::from(c.tree_count.get()));
            if !fits(tf, tc, nodes.len()) {
                return Err(corrupt("cell instance tree outside its section", at));
            }
            if tc > 0 {
                if tf < next_tree {
                    return Err(corrupt(
                        "cell instance trees overlap the previous cell's",
                        at,
                    ));
                }
                next_tree = tf + tc;
            }
            let leaves = (c.block_count.get() - c.ghost_block_count.get()) as usize;
            if (leaves == 0) != (tc == 0) || (tc as usize) < leaves {
                return Err(corrupt("cell instance tree does not match its blocks", at));
            }
            let tree = &nodes[tf as usize..(tf + tc) as usize];
            if tree[leaves..].iter().any(|n| n.count.get() & LEAF != 0) {
                return Err(corrupt("instance tree has a leaf without a block", at));
            }
            // Tiles. `loose_tile_bounds` clamps what it cannot represent, so every field it
            // trusts is bounded here.
            let tiled = flags & CELL_TILED != 0;
            let (first, count) = (c.tile_first.get(), u64::from(c.tile_count.get()));
            if !fits(first, count, tiles.len()) {
                return Err(corrupt("cell tiles outside their section", at));
            }
            if count > 0 {
                if first < next_tile {
                    return Err(corrupt("cell tiles overlap the previous cell's", at));
                }
                next_tile = first + count;
            }
            if c.tile_log2_side > 64 || u32::from(c.tile_leaf_level) > MAX_TILE_LEVEL {
                return Err(corrupt("tile root side or depth out of range", at));
            }
            if !tiled && count != 0 {
                return Err(corrupt("untiled cell has tiles", at));
            }
        }

        // What each cell's blocks, node summaries and tiles say, entry by entry. The cells' own
        // fields are in range by now, so these read only what they point at, and cells do not
        // depend on each other: a big index (millions of blocks) is checked on all the cores, and
        // the first cell in order that fails is the one reported either way.
        let dirs = Directories {
            blocks: dir,
            block_data,
            nodes,
            summaries,
            tiles,
            sums,
            tile_data,
        };
        let check = |(i, c): (usize, &CellRecord)| self.validate_cell_entries(i, c, &dirs);
        let failed = if dir.len() + tiles.len() < PARALLEL_VALIDATE_MIN {
            cells.iter().enumerate().map(check).find(Result::is_err)
        } else {
            use rayon::prelude::*;
            cells
                .par_iter()
                .enumerate()
                .map(check)
                .find_first(Result::is_err)
        };
        if let Some(Err(e)) = failed {
            return Err(e);
        }

        self.validate_child_counts(cells)?;
        self.validate_coverage(tiles, section::TILE_COVERAGE)?;
        self.validate_coverage(tiles, section::TILE_FINE_COVERAGE)?;

        let texts = self.recs::<TextTableRecord>(section::TEXT_TABLE);
        let mut last: Option<u64> = None;
        for t in texts {
            if last.is_some_and(|l| l >= t.number.get()) {
                return Err(corrupt(
                    "text table not in ascending order",
                    self.sec_start(section::TEXT_TABLE),
                ));
            }
            last = Some(t.number.get());
            self.string_bytes(t.string.get())?;
        }
        for r in self.recs::<LayerNameRecord>(section::LAYER_NAMES) {
            let at = self.sec_start(section::LAYER_NAMES);
            if r.flags.get() & !LAYER_NAME_TEXT != 0 || r.pad.get() != 0 {
                return Err(corrupt("layer name has unknown flags", at));
            }
            if r.layer_lo.get() > r.layer_hi.get() || r.datatype_lo.get() > r.datatype_hi.get() {
                return Err(corrupt("layer name range is reversed", at));
            }
            self.string_bytes(r.name.get())
                .map_err(|_| corrupt("layer name string id out of range", at))?;
        }
        for id in self.recs::<U32>(section::TOPS) {
            if id.get() >= self.cell_count {
                return Err(corrupt(
                    "top cell id out of range",
                    self.sec_start(section::TOPS),
                ));
            }
        }
        let by_name = self.recs::<U32>(section::CELLS_BY_NAME);
        if by_name.len() != cells.len() {
            return Err(corrupt(
                "cell name order has the wrong length",
                self.sec_start(section::CELLS_BY_NAME),
            ));
        }
        let mut prev: Option<&str> = None;
        for id in by_name {
            let c = cells.get(id.get() as usize).ok_or(corrupt(
                "cell id out of range in the name order",
                self.sec_start(section::CELLS_BY_NAME),
            ))?;
            let name = self.string(c.name.get())?;
            if prev.is_some_and(|p| p >= name) {
                return Err(corrupt(
                    "cell names not in ascending order",
                    self.sec_start(section::CELLS_BY_NAME),
                ));
            }
            prev = Some(name);
        }
        Ok(())
    }

    /// Checks every entry of the instance block directory, the node summaries and the tile
    /// directory that cell `i` (record `c`) points at; `validate` has checked that the ranges
    /// are inside their sections and that the cell's tree matches its blocks.
    fn validate_cell_entries(
        &self,
        i: usize,
        c: &CellRecord,
        d: &Directories<'_>,
    ) -> Result<(), IndexError> {
        let at = self.sec_start(section::CELLS) + (i * std::mem::size_of::<CellRecord>()) as u64;
        let (dir, block_data, nodes, summaries, tiles, sums, tile_data) = (
            d.blocks,
            d.block_data,
            d.nodes,
            d.summaries,
            d.tiles,
            d.sums,
            d.tile_data,
        );
        let (bf, bc) = (
            u64::from(c.block_first.get()),
            u64::from(c.block_count.get()),
        );
        let (tf, tc) = (u64::from(c.tree_first.get()), u64::from(c.tree_count.get()));
        let leaves = (c.block_count.get() - c.ghost_block_count.get()) as usize;
        let tree = &nodes[tf as usize..(tf + tc) as usize];
        let mut item = 0u32;
        for k in 0..bc as usize {
            let b = &dir[bf as usize + k];
            if !fits(b.data_offset.get(), u64::from(b.data_len.get()), block_data) {
                return Err(corrupt("instance block outside its section", at));
            }
            if u64::from(b.raw_len.get()) > MAX_BLOCK_RAW {
                return Err(corrupt("instance block raw length over the limit", at));
            }
            if k < leaves {
                let leaf = &tree[k];
                if b.first_item.get() != item
                    || leaf.first.get() != item
                    || leaf.count.get() != b.count.get() | LEAF
                    || b.count.get() & LEAF != 0
                {
                    return Err(corrupt("instance block does not match its tree leaf", at));
                }
                item = item
                    .checked_add(b.count.get())
                    .ok_or(corrupt("instance count overflows", at))?;
            }
        }

        if tc > 1 {
            let base = self.summary_base[i] as usize;
            if let Some(bad) =
                first_inconsistent_summary(tree, &summaries[base..base + tc as usize])
            {
                return Err(corrupt(
                    "node summary is not the sum of its children's",
                    self.sec_start(section::NODE_SUMMARIES)
                        + ((base + bad) * std::mem::size_of::<NodeSummaryRecord>()) as u64,
                ));
            }
        }

        let (first, count) = (c.tile_first.get(), u64::from(c.tile_count.get()));
        let mut prev: Option<(u8, u32, u32, u32)> = None;
        for (n, t) in tiles[first as usize..(first + count) as usize]
            .iter()
            .enumerate()
        {
            let tile_at = self.sec_start(section::TILE_DIR)
                + (first as usize + n) as u64 * std::mem::size_of::<TileRecord>() as u64;
            if t.level > c.tile_leaf_level {
                return Err(corrupt("tile level beyond the cell's levels", tile_at));
            }
            let grid = 1u64 << t.level;
            if u64::from(t.tx.get()) >= grid || u64::from(t.ty.get()) >= grid {
                return Err(corrupt("tile outside its level's grid", tile_at));
            }
            let key = (t.level, t.ty.get(), t.tx.get(), t.part.get());
            if prev.is_some_and(|p| p >= key) {
                return Err(corrupt("tiles not in ascending order", tile_at));
            }
            prev = Some(key);
            if !fits(t.data_offset.get(), u64::from(t.data_len.get()), tile_data)
                || u64::from(t.raw_len.get()) > MAX_BLOCK_RAW
            {
                return Err(corrupt("tile data outside its section", tile_at));
            }
            if !fits(
                t.summary_first.get(),
                u64::from(t.summary_count.get()),
                sums.len(),
            ) {
                return Err(corrupt("tile summaries outside their section", tile_at));
            }
        }
        Ok(())
    }

    /// The child counts' offset table and every run in it.
    fn validate_child_counts(&self, cells: &[CellRecord]) -> Result<(), IndexError> {
        let kind = section::CHILD_COUNTS;
        let at = self.sec_start(kind) + self.child_runs_at as u64;
        let sec = self
            .bytes()
            .get(self.secs[kind as usize].clone())
            .unwrap_or(&[]);
        let runs = &sec[self.child_runs_at.min(sec.len())..];
        for (i, cell) in cells.iter().enumerate() {
            let (a, b) = (self.child_offsets[i], self.child_offsets[i + 1]);
            // The offsets add up to the runs (checked when parsed), so these are in range.
            if cell.flags.get() & CELL_GHOST != 0 && b != a {
                return Err(corrupt("ghost cell has children", at + a));
            }
            if cell.block_count.get() == 0 && b != a {
                return Err(corrupt("cell without instances has children", at + a));
            }
            let depth = cell.depth_below.get();
            let mut order = None;
            children::walk_run(
                &runs[a as usize..b as usize],
                at + a,
                self.cell_count,
                &mut |c, _| {
                    // A child that is defined is strictly shallower than its parent, which is
                    // what lets a total be built bottom-up.
                    let child = &cells[c.0 as usize];
                    if child.flags.get() & CELL_GHOST == 0 && child.depth_below.get() >= depth {
                        order.get_or_insert(at + a);
                    }
                },
            )?;
            if let Some(offset) = order {
                return Err(IndexError::Corrupt {
                    what: "child is not shallower than its parent",
                    offset,
                });
            }
        }
        Ok(())
    }

    /// The coverage directory of `kind` (`TILE_COVERAGE` or `TILE_FINE_COVERAGE`) against the
    /// tile directory, and each blob against its section.
    fn validate_coverage(&self, tiles: &[TileRecord], kind: u32) -> Result<(), IndexError> {
        let at = self.sec_start(kind);
        let sec = self
            .bytes()
            .get(self.secs[kind as usize].clone())
            .unwrap_or(&[]);
        let dir_len = tiles.len() as u64 * std::mem::size_of::<CoverageRecord>() as u64;
        if dir_len > sec.len() as u64 {
            return Err(corrupt("tile coverage shorter than its directory", at));
        }
        let (dir, data) = sec.split_at(dir_len as usize);
        let dir = <[CoverageRecord]>::ref_from_bytes(dir)
            .map_err(|_| corrupt("tile coverage directory misaligned", at))?;
        for (n, (c, t)) in dir.iter().zip(tiles).enumerate() {
            let rec_at = at + (n * std::mem::size_of::<CoverageRecord>()) as u64;
            if c.data_len.get() == 0 {
                continue;
            }
            if !fits(c.data_offset.get(), u64::from(c.data_len.get()), data.len()) {
                return Err(corrupt("tile coverage outside its section", rec_at));
            }
            let raw = if kind == section::TILE_FINE_COVERAGE {
                crate::coverage::fine_raw_len(t.summary_count.get())
            } else {
                u64::from(t.summary_count.get()) * crate::coverage::CELLS as u64
            };
            if t.summary_count.get() == 0 || raw > MAX_BLOCK_RAW {
                return Err(corrupt(
                    "tile coverage does not match its summaries",
                    rec_at,
                ));
            }
        }
        Ok(())
    }

    /// Where the index file is.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Where the source it describes is: its full path, links followed, as it was when the index
    /// was opened, so it names the same file after the process changes folder.
    pub fn source_path(&self) -> &Path {
        &self.source_path
    }

    /// The source this index describes, named by its length and the hash the build took of its
    /// bytes: what a view document records, so a view opened on another revision can say so.
    pub fn source_fingerprint(&self) -> crate::hash::SourceFingerprint {
        let (length, _) = self.header_stat();
        crate::hash::SourceFingerprint {
            length,
            hash: self.header_hash(),
        }
    }

    /// What the index says about its source and its build.
    pub fn header(&self) -> HeaderInfo<'_> {
        HeaderInfo {
            kind: self.kind,
            strict: self.flags & SOURCE_STRICT != 0,
            cblock: self.flags & SOURCE_CBLOCK != 0,
            gzip: self.flags & SOURCE_GZIP != 0,
            tile_all: self.flags & SOURCE_TILE_ALL != 0,
            meters_per_dbu: self.meters_per_dbu,
            user_units_per_dbu: self.user_units_per_dbu,
            tool_version: self.string(self.tool_version).unwrap_or(""),
            built_at: self.built_at,
        }
    }

    /// The length in bytes of the section of this `section::` kind.
    pub fn section_len(&self, kind: u32) -> u64 {
        self.secs.get(kind as usize).map_or(0, |r| r.len() as u64)
    }

    /// How many cells it holds, ghosts included.
    pub fn cell_count(&self) -> u32 {
        self.cell_count
    }

    pub(crate) fn cell_record(&self, id: CellId) -> Result<&CellRecord, IndexError> {
        self.recs::<CellRecord>(section::CELLS)
            .get(id.0 as usize)
            .ok_or(IndexError::NoSuchCell {
                id: id.0,
                count: self.cell_count,
            })
    }

    /// One cell's record, or `NoSuchCell` for an id the index does not have.
    pub fn cell(&self, id: CellId) -> Result<CellInfo<'_>, IndexError> {
        let c = self.cell_record(id)?;
        let flags = c.flags.get();
        Ok(CellInfo {
            id,
            name: self.string(c.name.get())?,
            bbox: (flags & CELL_HAS_BBOX != 0).then(|| Rect {
                min: Point::new(c.bbox_min_x.get(), c.bbox_min_y.get()),
                max: Point::new(c.bbox_max_x.get(), c.bbox_max_y.get()),
            }),
            source_range: c.source_start.get()..c.source_end.get(),
            shape_records: c.shape_records.get(),
            text_records: c.text_records.get(),
            instance_count: c.instance_count.get(),
            tiled: flags & CELL_TILED != 0,
            ghost: flags & CELL_GHOST != 0,
            depth_below: c.depth_below.get(),
        })
    }

    /// The cell with this name, by binary search over the name order.
    pub fn cell_by_name(&self, name: &str) -> Option<CellId> {
        let cells = self.recs::<CellRecord>(section::CELLS);
        let order = self.recs::<U32>(section::CELLS_BY_NAME);
        let at = order
            .binary_search_by(|id| {
                let n = cells
                    .get(id.get() as usize)
                    .and_then(|c| self.string(c.name.get()).ok())
                    .unwrap_or("");
                n.cmp(name)
            })
            .ok()?;
        Some(CellId(order[at].get()))
    }

    /// Every cell's id, in the order the source held them.
    pub fn cells(&self) -> impl Iterator<Item = CellId> + use<> {
        (0..self.cell_count).map(CellId)
    }

    /// The cells nothing places, which is where a walk of the hierarchy starts.
    pub fn top_cells(&self) -> Vec<CellId> {
        self.recs::<U32>(section::TOPS)
            .iter()
            .map(|id| CellId(id.get()))
            .collect()
    }

    fn layer_runs(&self) -> &[u8] {
        self.bytes()
            .get(self.secs[section::LAYER_COUNTS as usize].clone())
            .unwrap_or(&[])
    }

    /// What one cell holds per layer, from the stored counts rather than from a read.
    pub fn layer_counts(&self, id: CellId) -> Result<Vec<LayerCount>, IndexError> {
        let c = self.cell_record(id)?;
        let table = self.recs::<LayerKeyRecord>(section::LAYERS);
        let mut out = Vec::new();
        walk_run(
            self.layer_runs(),
            c.layer_first.get(),
            c.layer_count.get(),
            table.len(),
            &mut |e| {
                let key = &table[e.id as usize];
                out.push(LayerCount {
                    key: LayerKey {
                        layer: key.layer.get(),
                        datatype: key.datatype.get(),
                    },
                    text: e.text,
                    records: e.records,
                    expanded: e.expanded,
                });
            },
        )?;
        Ok(out)
    }

    /// Every layer any cell uses, ascending.
    pub fn layers(&self) -> Result<Vec<LayerKey>, IndexError> {
        Ok(self
            .recs::<LayerKeyRecord>(section::LAYERS)
            .iter()
            .map(|r| LayerKey {
                layer: r.layer.get(),
                datatype: r.datatype.get(),
            })
            .collect())
    }

    fn block_record(&self, id: CellId, k: u32) -> Result<&InstanceBlockRecord, IndexError> {
        let c = self.cell_record(id)?;
        if k >= c.block_count.get() {
            return Err(corrupt(
                "instance block index out of range",
                self.sec_start(section::INSTANCE_BLOCK_DIR),
            ));
        }
        self.recs::<InstanceBlockRecord>(section::INSTANCE_BLOCK_DIR)
            .get(c.block_first.get() as usize + k as usize)
            .ok_or(corrupt(
                "instance block outside its section",
                self.sec_start(section::INSTANCE_BLOCK_DIR),
            ))
    }

    /// Decodes block `k` of a cell (ghost blocks follow the leaf blocks).
    pub fn instance_block(
        &self,
        id: CellId,
        k: u32,
        sink: &mut dyn FnMut(Instance) -> Control,
    ) -> Result<(), IndexError> {
        self.instance_block_within(id, k, DEFAULT_DECODE_BYTES, sink)
    }

    /// How many instance blocks a cell has: its leaf blocks, then its ghost blocks. Block `k` of
    /// [`instance_block`](Self::instance_block) is valid for `k` below this.
    pub fn instance_block_count(&self, id: CellId) -> Result<u32, IndexError> {
        Ok(self.cell_record(id)?.block_count.get())
    }

    /// How many instances block `k` of a cell holds, as the index says.
    pub fn instance_block_len(&self, id: CellId, k: u32) -> Result<u32, IndexError> {
        Ok(self.block_record(id, k)?.count.get())
    }

    /// [`instance_block`](Self::instance_block) taking at most `budget` bytes for the block (see
    /// [`decode_instances_within`]).
    pub fn instance_block_within(
        &self,
        id: CellId,
        k: u32,
        budget: u64,
        sink: &mut dyn FnMut(Instance) -> Control,
    ) -> Result<(), IndexError> {
        self.decode_block(self.block_record(id, k)?, budget, sink)
    }

    fn decode_block(
        &self,
        b: &InstanceBlockRecord,
        budget: u64,
        sink: &mut dyn FnMut(Instance) -> Control,
    ) -> Result<(), IndexError> {
        let data = self.range_of(
            section::INSTANCE_BLOCK_DATA,
            b.data_offset.get(),
            u64::from(b.data_len.get()),
        )?;
        decode_instances_within(
            data,
            b.raw_len.get(),
            b.crc32.get(),
            b.count.get(),
            self.cell_count,
            budget,
            sink,
        )
    }

    /// Every instance of a cell, block by block in order, until the sink says `Stop`.
    pub fn instances(
        &self,
        id: CellId,
        sink: &mut dyn FnMut(Instance) -> Control,
    ) -> Result<(), IndexError> {
        let c = self.cell_record(id)?;
        let mut stopped = false;
        for k in 0..c.block_count.get() {
            let b = self.block_record(id, k)?;
            self.decode_block(b, DEFAULT_DECODE_BYTES, &mut |i| {
                let control = sink(i);
                stopped = control == Control::Stop;
                control
            })?;
            if stopped {
                break;
            }
        }
        Ok(())
    }

    /// The instances the cell's tree indexes: the sum over its leaf blocks.
    pub fn instance_item_count(&self, id: CellId) -> Result<u32, IndexError> {
        let c = self.cell_record(id)?;
        let leaves = c.block_count.get() - c.ghost_block_count.get();
        if leaves == 0 {
            return Ok(0);
        }
        // The blocks hold consecutive runs of the items, and leaf `k` of the tree is block `k`
        // with the same run (`validate` checks both), so the last leaf ends at the last item.
        // This keeps the cost of a cell with millions of blocks off every walk that visits it.
        let last = self
            .instance_tree(id)?
            .get(leaves as usize - 1)
            .ok_or(corrupt(
                "cell instance tree does not match its blocks",
                self.sec_start(section::INSTANCE_TREES),
            ))?;
        Ok(last.first.get().saturating_add(last.count.get() & !LEAF))
    }

    /// The R-tree over a cell's instance blocks, empty for a cell whose tree is one node.
    pub fn instance_tree(&self, id: CellId) -> Result<&[Node], IndexError> {
        let c = self.cell_record(id)?;
        let all = self.recs::<Node>(section::INSTANCE_TREES);
        let first = c.tree_first.get() as usize;
        all.get(first..first + c.tree_count.get() as usize)
            .ok_or(corrupt(
                "cell instance tree outside its section",
                self.sec_start(section::INSTANCE_TREES),
            ))
    }

    /// A cell's tile records, empty for a cell that was not tiled.
    pub fn tiles(&self, id: CellId) -> Result<&[TileRecord], IndexError> {
        let c = self.cell_record(id)?;
        let all = self.recs::<TileRecord>(section::TILE_DIR);
        let first = c.tile_first.get();
        if !fits(first, u64::from(c.tile_count.get()), all.len()) {
            return Err(corrupt(
                "cell tiles outside their section",
                self.sec_start(section::TILE_DIR),
            ));
        }
        Ok(&all[first as usize..first as usize + c.tile_count.get() as usize])
    }

    /// A cell's distinct children with their total multiplicities, ascending by child id: the
    /// sum over the cell's instances of each child of their repetition counts (one for an
    /// instance without one), saturating. Ghost children are listed; a ghost cell has none.
    pub fn child_counts(&self, id: CellId) -> Result<Vec<(CellId, u64)>, IndexError> {
        let kind = section::CHILD_COUNTS;
        let at = self.sec_start(kind) + self.child_runs_at as u64;
        self.cell_record(id)?;
        let sec = self
            .bytes()
            .get(self.secs[kind as usize].clone())
            .unwrap_or(&[]);
        let bad = || corrupt("child counts outside their section", at);
        let runs = sec.get(self.child_runs_at..).ok_or_else(bad)?;
        let (a, b) = (
            *self.child_offsets.get(id.0 as usize).ok_or_else(bad)?,
            *self.child_offsets.get(id.0 as usize + 1).ok_or_else(bad)?,
        );
        let run = (a <= b)
            .then(|| runs.get(a as usize..b as usize))
            .flatten()
            .ok_or_else(bad)?;
        let mut out = Vec::new();
        children::walk_run(run, at + a, self.cell_count, &mut |c, n| out.push((c, n)))?;
        Ok(out)
    }

    /// One summary per node of the cell's instance tree, in node order; none (an empty slice) for a
    /// tree of a single node.
    pub fn node_summaries(&self, id: CellId) -> Result<&[NodeSummaryRecord], IndexError> {
        let c = self.cell_record(id)?;
        if c.tree_count.get() < 2 {
            return Ok(&[]);
        }
        let all = self.recs::<NodeSummaryRecord>(section::NODE_SUMMARIES);
        let first = self.summary_base.get(id.0 as usize).copied().unwrap_or(0) as usize;
        all.get(first..first + c.tree_count.get() as usize)
            .ok_or(corrupt(
                "node summaries outside their section",
                self.sec_start(section::NODE_SUMMARIES),
            ))
    }

    /// The coverage grids of tile `n` of a cell's tile directory (`Index::tiles`): one grid of
    /// `coverage::CELLS` bytes for each of the tile's summaries, in that order, or `None` for a
    /// tile without any.
    pub fn tile_coverage(&self, id: CellId, n: usize) -> Result<Option<Vec<u8>>, IndexError> {
        let Some((tile, rec, data)) = self.coverage_blob(id, n, section::TILE_COVERAGE)? else {
            return Ok(None);
        };
        if tile.summary_count.get() as usize > crate::coverage::COVERAGE_MAX_LAYERS {
            return Ok(None);
        }
        crate::coverage::decode(data, tile.summary_count.get(), rec.crc32.get()).map(Some)
    }

    /// The fine coverage grids of tile `n` of a cell's tile directory: for each of the tile's
    /// summaries, in that order, a grid of `coverage::FINE_CELLS` values over the box the grids
    /// span, or `None` for the summary; `None` altogether for a tile part without any (a sparse
    /// one).
    pub fn tile_fine_coverage(
        &self,
        id: CellId,
        n: usize,
    ) -> Result<Option<crate::coverage::FineGrids>, IndexError> {
        let Some((tile, rec, data)) = self.coverage_blob(id, n, section::TILE_FINE_COVERAGE)?
        else {
            return Ok(None);
        };
        if tile.summary_count.get() as usize > crate::coverage::FINE_MAX_LAYERS {
            return Ok(None);
        }
        crate::coverage::decode_fine(data, tile.summary_count.get(), rec.crc32.get()).map(Some)
    }

    /// The box the fine grids of tile `n` span, read from the blob's head without inflating or
    /// checking it; `None` when the tile has no fine grids (or too many layers for them).
    pub fn tile_fine_box(&self, id: CellId, n: usize) -> Result<Option<Rect>, IndexError> {
        let Some((tile, _, data)) = self.coverage_blob(id, n, section::TILE_FINE_COVERAGE)? else {
            return Ok(None);
        };
        if tile.summary_count.get() as usize > crate::coverage::FINE_MAX_LAYERS {
            return Ok(None);
        }
        Ok(crate::coverage::peek_fine_box(data))
    }

    /// The tile record, coverage record and blob of tile `n` of a cell in the coverage section
    /// `kind`; `None` when the tile has no blob there.
    fn coverage_blob(
        &self,
        id: CellId,
        n: usize,
        kind: u32,
    ) -> Result<Option<CoverageBlob<'_>>, IndexError> {
        let c = self.cell_record(id)?;
        let tile = self.tiles(id)?.get(n).ok_or(corrupt(
            "tile index out of range",
            self.sec_start(section::TILE_DIR),
        ))?;
        let at = self.sec_start(kind);
        let sec = self
            .bytes()
            .get(self.secs[kind as usize].clone())
            .unwrap_or(&[]);
        let entry = std::mem::size_of::<CoverageRecord>();
        let dir_len = self.recs::<TileRecord>(section::TILE_DIR).len() * entry;
        let bad = || corrupt("tile coverage outside its section", at);
        let slot = (c.tile_first.get() as usize + n) * entry;
        let rec = sec
            .get(slot..slot + entry)
            .and_then(|b| CoverageRecord::ref_from_bytes(b).ok())
            .ok_or_else(bad)?;
        if rec.data_len.get() == 0 {
            return Ok(None);
        }
        let data: &[u8] = sec
            .get(dir_len..)
            .and_then(|d| {
                let (o, l) = (rec.data_offset.get(), u64::from(rec.data_len.get()));
                fits(o, l, d.len()).then(|| &d[o as usize..(o + l) as usize])
            })
            .ok_or_else(bad)?;
        Ok(Some((tile, rec, data)))
    }

    /// One tile part's summaries, which is what it holds per layer.
    pub fn tile_summaries(&self, t: &TileRecord) -> Result<&[TileSummaryRecord], IndexError> {
        let all = self.recs::<TileSummaryRecord>(section::TILE_SUMMARIES);
        let first = t.summary_first.get();
        if !fits(first, u64::from(t.summary_count.get()), all.len()) {
            return Err(corrupt(
                "tile summaries outside their section",
                self.sec_start(section::TILE_SUMMARIES),
            ));
        }
        Ok(&all[first as usize..first as usize + t.summary_count.get() as usize])
    }

    /// A tile's compressed bytes, with the tile's checksum verified.
    pub fn tile_data(&self, t: &TileRecord) -> Result<&[u8], IndexError> {
        let data = self.range_of(
            section::TILE_DATA,
            t.data_offset.get(),
            u64::from(t.data_len.get()),
        )?;
        if crc32fast::hash(data) != t.crc32.get() {
            return Err(corrupt(
                "tile checksum mismatch",
                self.sec_start(section::TILE_DATA) + t.data_offset.get(),
            ));
        }
        Ok(data)
    }

    fn range_of(&self, kind: u32, offset: u64, len: u64) -> Result<&[u8], IndexError> {
        let sec = self
            .bytes()
            .get(self.secs[kind as usize].clone())
            .unwrap_or(&[]);
        if !fits(offset, len, sec.len()) {
            return Err(corrupt(
                "data outside its section",
                self.sec_start(kind) + offset,
            ));
        }
        Ok(&sec[offset as usize..(offset + len) as usize])
    }

    /// The string of the text with this number in the source.
    pub fn text_string(&self, number: u64) -> Result<&str, IndexError> {
        let table = self.recs::<TextTableRecord>(section::TEXT_TABLE);
        let at = table
            .binary_search_by_key(&number, |r| r.number.get())
            .map_err(|_| corrupt("unknown text number", self.sec_start(section::TEXT_TABLE)))?;
        self.string(table[at].string.get())
    }

    /// The OASIS LAYERNAME records in file order (§19); empty for GDSII and for a file with none.
    pub fn layer_names(&self) -> Result<Vec<LayerNameEntry>, IndexError> {
        self.recs::<LayerNameRecord>(section::LAYER_NAMES)
            .iter()
            .map(|r| {
                Ok(LayerNameEntry {
                    name: self.string(r.name.get())?.to_owned(),
                    layers: r.layer_lo.get()..=r.layer_hi.get(),
                    datatypes: r.datatype_lo.get()..=r.datatype_hi.get(),
                    text: r.flags.get() & LAYER_NAME_TEXT != 0,
                })
            })
            .collect()
    }

    /// The properties of `cell` and of its elements, which a shape, text or instance names with
    /// its `properties` field; empty when it has none. They are in sections no query reads, so
    /// this is the only thing that pays for them.
    pub fn properties(&self, cell: CellId) -> Result<CellProperties, IndexError> {
        self.cell_record(cell)?;
        self.property_blocks(cell.0)
    }

    /// The file's own properties (an OASIS file's, after START), in file order. Empty for GDSII,
    /// which has none.
    pub fn file_properties(&self) -> Result<Vec<Property>, IndexError> {
        Ok(self.property_blocks(FILE_PROPERTIES)?.cell)
    }

    /// How many properties the index holds, the file's and every cell's and element's, read from
    /// the property directory alone.
    pub fn property_count(&self) -> u64 {
        self.recs::<PropertyDirRecord>(section::PROPERTY_DIR)
            .iter()
            .map(|r| u64::from(r.count.get()))
            .sum()
    }

    fn property_blocks(&self, cell: u32) -> Result<CellProperties, IndexError> {
        let dir = self.recs::<PropertyDirRecord>(section::PROPERTY_DIR);
        let first = dir.partition_point(|r| r.cell.get() < cell);
        let mut out = CellProperties::default();
        for r in dir[first..].iter().take_while(|r| r.cell.get() == cell) {
            let data = self.range_of(
                section::PROPERTY_DATA,
                r.data_offset.get(),
                u64::from(r.data_len.get()),
            )?;
            let block = crate::properties::decode_block(data, r.raw_len.get(), r.crc32.get())?;
            if out
                .elements
                .last()
                .zip(block.elements.first())
                .is_some_and(|((a, _), (b, _))| b <= a)
                || (!block.cell.is_empty() && !(out.cell.is_empty() && out.elements.is_empty()))
            {
                return Err(corrupt(
                    "property blocks out of order",
                    self.sec_start(section::PROPERTY_DIR),
                ));
            }
            out.cell.extend(block.cell);
            out.elements.extend(block.elements);
        }
        Ok(out)
    }

    /// The name of the first LAYERNAME record that holds `key`, among those for text when `text`
    /// is set and for geometry otherwise.
    pub fn layer_name(&self, key: LayerKey, text: bool) -> Result<Option<String>, IndexError> {
        for r in self.recs::<LayerNameRecord>(section::LAYER_NAMES) {
            if (r.flags.get() & LAYER_NAME_TEXT != 0) == text
                && (r.layer_lo.get()..=r.layer_hi.get()).contains(&key.layer)
                && (r.datatype_lo.get()..=r.datatype_hi.get()).contains(&key.datatype)
            {
                return Ok(Some(self.string(r.name.get())?.to_owned()));
            }
        }
        Ok(None)
    }

    /// The source's bytes, mapped.
    pub fn source_bytes(&self) -> &[u8] {
        AsRef::<[u8]>::as_ref(&*self.source)
    }

    /// The build's metadata section, which holds the facts no record has a field for.
    pub fn meta(&self) -> &str {
        self.bytes()
            .get(self.secs[section::META as usize].clone())
            .and_then(|b| std::str::from_utf8(b).ok())
            .unwrap_or("")
    }
}

fn verified_path(index_path: &Path) -> PathBuf {
    let mut p = index_path.as_os_str().to_owned();
    p.push(".verified");
    p.into()
}

/// How long `<index>.verified` is: three numbers of eight bytes.
pub(crate) const VERIFIED_LEN: u64 = 24;

/// Whether what is at `path` may be replaced or removed as `<index>.verified`: nothing, a link,
/// or a file that is empty or as long as one. Anything else is a file somebody named there, a
/// layout among them, and is left as it is.
fn replaceable_record(path: &Path) -> bool {
    fs::symlink_metadata(path).map_or(true, |m| {
        m.is_symlink() || (m.is_file() && matches!(m.len(), 0 | VERIFIED_LEN))
    })
}

/// Removes `<index>.verified` beside `index_path`, when it is one ([`replaceable_record`]).
pub(crate) fn clear_verified(index_path: &Path) {
    let path = verified_path(index_path);
    if replaceable_record(&path) {
        let _ = fs::remove_file(path);
    }
}

/// `(build_unix_secs, source_len, mtime)` from `<index>.verified`.
fn read_verified(index_path: &Path) -> Option<(u64, u64, u64)> {
    use std::io::Read;
    let mut b = Vec::with_capacity(25);
    File::open(verified_path(index_path))
        .ok()?
        .take(25)
        .read_to_end(&mut b)
        .ok()?;
    if b.len() as u64 != VERIFIED_LEN {
        return None;
    }
    let n = |i: usize| u64::from_le_bytes(b[i * 8..i * 8 + 8].try_into().expect("8 bytes"));
    Some((n(0), n(1), n(2)))
}

/// Records that the source was hashed and found unchanged at this length and mtime. Best effort:
/// a user who cannot write beside a shared index simply hashes again next time.
fn write_verified(index_path: &Path, build: u64, len: u64, mtime: u64) {
    let path = verified_path(index_path);
    if !replaceable_record(&path) {
        return;
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(
        ".{}.{}",
        std::process::id(),
        crate::store::random_u32()
    ));
    let tmp = PathBuf::from(tmp);
    let mut b = Vec::with_capacity(24);
    for v in [build, len, mtime] {
        b.extend_from_slice(&v.to_le_bytes());
    }
    if fs::write(&tmp, &b).is_err() || fs::rename(&tmp, &path).is_err() {
        let _ = fs::remove_file(&tmp);
    }
}
