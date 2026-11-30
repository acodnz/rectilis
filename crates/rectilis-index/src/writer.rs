// SPDX-License-Identifier: MIT OR Apache-2.0
//! Writes an index file: records are appended to one temporary file per section as the build
//! goes, then `publish` lays the header, section table and sections out in the final file.
use std::borrow::Cow;
use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use zerocopy::IntoBytes;
use zerocopy::little_endian::{F64, U32, U64};

use crate::disk::DiskMeter;
use crate::format::*;
use crate::layers::{LayerEntry, put_run};
use crate::model::LayerKey;
use crate::rtree::{Node, sum_up};

/// Sections shorter than this carry a CRC32 that is checked when the index is opened.
pub const CRC_AT_OPEN_LIMIT: u64 = 64 << 20;

/// The directory and the data of `section::TILE_COVERAGE` are written to files of their own, as
/// the directory's length is only known at the end.
const COVERAGE_DIR: u32 = 100;
const COVERAGE_DATA: u32 = 101;
/// The same for `section::TILE_FINE_COVERAGE`.
const FINE_DIR: u32 = 102;
const FINE_DATA: u32 = 103;

/// Kinds whose records are appended to a temporary file as they arrive: the `section::` kinds
/// that are built up that way, and the two halves of the coverage section.
const FILE_KINDS: [u32; 14] = [
    section::LAYER_COUNTS,
    section::INSTANCE_BLOCK_DIR,
    section::INSTANCE_BLOCK_DATA,
    section::INSTANCE_TREES,
    section::TILE_DIR,
    section::TILE_SUMMARIES,
    section::TILE_DATA,
    section::CHILD_COUNTS,
    section::NODE_SUMMARIES,
    COVERAGE_DIR,
    COVERAGE_DATA,
    FINE_DIR,
    FINE_DATA,
    section::PROPERTY_DATA,
];

/// Every kind the file holds, in file order.
const ALL_KINDS: [u32; 21] = [
    1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21,
];

/// Gives identical strings one id, in order of first use.
#[derive(Default)]
pub struct StringInterner {
    ids: HashMap<Arc<str>, u32>,
    list: Vec<Arc<str>>,
    /// More strings were interned than ids can number; the writer refuses to publish.
    overflowed: bool,
}

impl StringInterner {
    /// The id of `s`, interning it if this is the first time it is seen.
    pub fn intern(&mut self, s: &str) -> u32 {
        if let Some(&id) = self.ids.get(s) {
            return id;
        }
        let Ok(id) = u32::try_from(self.list.len()) else {
            self.overflowed = true;
            return 0;
        };
        let shared: Arc<str> = Arc::from(s);
        self.ids.insert(Arc::clone(&shared), id);
        self.list.push(shared);
        id
    }

    /// The length in bytes of string `id`; 0 for one that is not interned.
    pub fn len_of(&self, id: u32) -> usize {
        self.list.get(id as usize).map_or(0, |s| s.len())
    }

    /// The id of `s` if it has been interned.
    pub fn lookup(&self, s: &str) -> Option<u32> {
        self.ids.get(s).copied()
    }

    /// How many distinct strings have been interned.
    pub fn len(&self) -> usize {
        self.list.len()
    }

    /// Whether none have.
    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }

    /// The length of the encoded section.
    fn encoded_len(&self) -> u64 {
        let total: usize = self.list.iter().map(|s| s.len()).sum();
        (8 + (self.list.len() + 1) * 8 + total) as u64
    }

    /// `count`, then `count + 1` offsets into the bytes that follow.
    fn encode(&self) -> Vec<u8> {
        let total: usize = self.list.iter().map(|s| s.len()).sum();
        let mut out = Vec::with_capacity(8 + (self.list.len() + 1) * 8 + total);
        out.extend_from_slice(&(self.list.len() as u64).to_le_bytes());
        let mut at = 0u64;
        out.extend_from_slice(&at.to_le_bytes());
        for s in &self.list {
            at += s.len() as u64;
            out.extend_from_slice(&at.to_le_bytes());
        }
        for s in &self.list {
            out.extend_from_slice(s.as_bytes());
        }
        out
    }
}

/// One append-only section file. Its CRC32 is kept as it grows, so that publishing does not read
/// it again for the sum.
struct SectionFile {
    path: PathBuf,
    out: Option<BufWriter<File>>,
    len: u64,
    crc: crc32fast::Hasher,
    meter: Arc<DiskMeter>,
}

impl SectionFile {
    fn create(dir: &Path, kind: u32, meter: Arc<DiskMeter>) -> io::Result<SectionFile> {
        let path = dir.join(format!("sec.{kind}"));
        let out = Some(BufWriter::new(File::create(&path)?));
        Ok(SectionFile {
            path,
            out,
            len: 0,
            crc: crc32fast::Hasher::new(),
            meter,
        })
    }

    fn append(&mut self, bytes: &[u8]) -> io::Result<()> {
        let out = self.out.as_mut().expect("the section file is still open");
        out.write_all(bytes)?;
        self.crc.update(bytes);
        self.len += bytes.len() as u64;
        self.meter.add(bytes.len() as u64);
        Ok(())
    }

    /// Writes what is buffered to the file, so that a reader that opens it sees every byte
    /// appended so far. The file stays open for appending.
    fn flush(&mut self) -> io::Result<()> {
        if let Some(out) = self.out.as_mut() {
            out.flush()?;
        }
        Ok(())
    }

    /// Flushes and closes the file for reading.
    fn close(&mut self) -> io::Result<()> {
        if let Some(mut out) = self.out.take() {
            out.flush()?;
        }
        Ok(())
    }
}

/// Bytes moved at a time when a section file is copied into the index.
const COPY_CHUNK: usize = 4 << 20;

/// Writes `bytes` at `pos` of `file`.
fn write_at(file: &mut File, pos: u64, bytes: &[u8]) -> io::Result<()> {
    file.seek(SeekFrom::Start(pos))?;
    file.write_all(bytes)
}

/// The index being built: one file per section, copied into the index when it is
/// published.
pub struct IndexWriter {
    files: Vec<SectionFile>,
    meter: Arc<DiskMeter>,
    strings: StringInterner,
    cells: Vec<CellRecord>,
    text_table: Vec<TextTableRecord>,
    layer_names: Vec<LayerNameRecord>,
    property_dir: Vec<PropertyDirRecord>,
    layers: Vec<LayerKeyRecord>,
    tops: Vec<u32>,
    cells_by_name: Vec<u32>,
    meta: String,
    layer_bytes: u64,
    /// Where each cell's run starts in the child counts, and past the last one pushed.
    child_offsets: Vec<u64>,
    blocks: u32,
    tree_nodes: u32,
    summaries: u64,
    /// The first write error; later pushes are skipped and `publish` returns it.
    error: Option<io::Error>,
    /// Looked at before each section and each `COPY_CHUNK` that `publish` moves.
    cancel: Option<crate::model::CancelFlag>,
}

fn check_flag(cancel: Option<&crate::model::CancelFlag>) -> io::Result<()> {
    if cancel.is_some_and(crate::model::CancelFlag::is_cancelled) {
        return Err(crate::error::cancelled_io());
    }
    Ok(())
}

fn invalid(what: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, what)
}

impl IndexWriter {
    /// Creates the section files `<dir>/sec.<kind>`.
    pub fn create(dir: &Path) -> io::Result<IndexWriter> {
        IndexWriter::create_metered(dir, Arc::new(DiskMeter::default()))
    }

    /// `create`, counting the bytes of the section files and of the index file in `meter`.
    pub(crate) fn create_metered(dir: &Path, meter: Arc<DiskMeter>) -> io::Result<IndexWriter> {
        let files = FILE_KINDS
            .iter()
            .map(|&kind| SectionFile::create(dir, kind, meter.clone()))
            .collect::<io::Result<Vec<_>>>()?;
        Ok(IndexWriter {
            files,
            meter,
            strings: StringInterner::default(),
            cells: Vec::new(),
            text_table: Vec::new(),
            layer_names: Vec::new(),
            property_dir: Vec::new(),
            layers: Vec::new(),
            tops: Vec::new(),
            cells_by_name: Vec::new(),
            meta: String::new(),
            layer_bytes: 0,
            child_offsets: vec![0],
            blocks: 0,
            tree_nodes: 0,
            summaries: 0,
            error: None,
            cancel: None,
        })
    }

    /// Makes `publish` give up, with the error that `IndexError::from` reads as `Cancelled`,
    /// once `cancel` is set.
    pub(crate) fn set_cancel(&mut self, cancel: Option<crate::model::CancelFlag>) {
        self.cancel = cancel;
    }

    fn check_cancel(&self) -> io::Result<()> {
        check_flag(self.cancel.as_ref())
    }

    /// The string table, to intern into.
    pub fn strings(&mut self) -> &mut StringInterner {
        &mut self.strings
    }

    /// The number of instance blocks pushed so far.
    pub fn block_count(&self) -> u32 {
        self.blocks
    }

    /// The string table, to read.
    pub fn strings_ref(&self) -> &StringInterner {
        &self.strings
    }

    fn file(&mut self, kind: u32) -> &mut SectionFile {
        let at = FILE_KINDS
            .iter()
            .position(|&k| k == kind)
            .expect("a section file kind");
        &mut self.files[at]
    }

    /// Appends to a section file, remembering the first failure.
    fn append(&mut self, kind: u32, bytes: &[u8]) {
        if self.error.is_some() {
            return;
        }
        if let Err(e) = self.file(kind).append(bytes) {
            self.error = Some(e);
        }
    }

    fn fail(&mut self, what: &'static str) {
        self.error.get_or_insert_with(|| invalid(what));
    }

    /// Appends a cell record and returns its id. Past what an id can number the writer
    /// refuses to publish rather than wrapping.
    pub fn push_cell(&mut self, record: &CellRecord) -> u32 {
        let Ok(id) = u32::try_from(self.cells.len()) else {
            self.fail("more than 2^32 cells");
            return 0;
        };
        self.cells.push(*record);
        id
    }

    /// Edits a cell pushed earlier; an id that was never pushed is ignored.
    pub fn patch_cell(&mut self, id: u32, f: impl FnOnce(&mut CellRecord)) {
        if let Some(cell) = self.cells.get_mut(id as usize) {
            f(cell);
        }
    }

    /// The distinct layers, strictly ascending; the entries of `push_layer_counts` refer to them
    /// by index.
    pub fn set_layers(&mut self, keys: &[LayerKey]) {
        self.layers = keys
            .iter()
            .map(|k| LayerKeyRecord {
                layer: U64::new(k.layer),
                datatype: U64::new(k.datatype),
            })
            .collect();
    }

    /// Appends one cell's run of layer counts; returns its byte offset in the section and its
    /// entry count.
    pub fn push_layer_counts(&mut self, entries: &[LayerEntry]) -> (u64, u32) {
        let mut run = Vec::with_capacity(entries.len() * 4);
        put_run(&mut run, entries);
        match u32::try_from(entries.len()) {
            Ok(count) => self.push_layer_run(&run, count),
            Err(_) => {
                self.fail("too many layer counts for one cell");
                (self.layer_bytes, 0)
            }
        }
    }

    /// Appends already-encoded entries; `count` is how many they hold.
    pub fn push_layer_run(&mut self, run: &[u8], count: u32) -> (u64, u32) {
        let first = self.layer_bytes;
        self.append(section::LAYER_COUNTS, run);
        self.layer_bytes += run.len() as u64;
        (first, count)
    }

    /// Appends the next cell's children with their multiplicities, ascending by child id. Cells
    /// take their runs in the order they were pushed; a cell never given one has none.
    pub fn push_child_counts(&mut self, entries: &[(u32, u64)]) {
        let mut run = Vec::with_capacity(entries.len() * 4);
        crate::children::put_run(&mut run, entries);
        self.append(section::CHILD_COUNTS, &run);
        let end = self.child_offsets.last().copied().unwrap_or(0) + run.len() as u64;
        self.child_offsets.push(end);
    }

    /// The bytes of the cell, layer-count, layer, string and text-table sections as they stand.
    pub fn table_bytes(&self) -> u64 {
        (self.cells.len() * std::mem::size_of::<CellRecord>()
            + self.layers.len() * std::mem::size_of::<LayerKeyRecord>()
            + self.text_table.len() * std::mem::size_of::<TextTableRecord>()
            + self.layer_names.len() * std::mem::size_of::<LayerNameRecord>()) as u64
            + self.layer_bytes
            + self.strings.encoded_len()
    }

    /// Stores `data` after the previous blocks, sets the record's offset and length and returns the
    /// block's index in the directory.
    pub fn push_instance_block(&mut self, mut record: InstanceBlockRecord, data: &[u8]) -> u32 {
        let Ok(len) = u32::try_from(data.len()) else {
            self.fail("instance block over 4 GiB");
            return self.blocks;
        };
        record.data_offset = U64::new(self.file(section::INSTANCE_BLOCK_DATA).len);
        record.data_len = U32::new(len);
        self.append(section::INSTANCE_BLOCK_DATA, data);
        self.append(section::INSTANCE_BLOCK_DIR, record.as_bytes());
        self.blocks += 1;
        self.blocks - 1
    }

    /// Appends one cell's tree with a summary for each node (see [`NodeSummaryRecord`]), except
    /// that a tree of a single node gets none; node
    /// indices inside it stay relative to the tree. Returns the index of its first node in the
    /// section and its node count.
    pub fn push_tree_with(
        &mut self,
        nodes: &[Node],
        summaries: &[NodeSummaryRecord],
    ) -> (u32, u32) {
        if summaries.len() != nodes.len() {
            self.fail("node summaries do not match the nodes");
            return (self.tree_nodes, 0);
        }
        let at = self.push_tree_nodes(nodes);
        // A tree of one node (one leaf block) has no summary: the cell's own child counts give
        // what a summary would, and a query reads the one block instead.
        if at.1 > 1 {
            self.append(section::NODE_SUMMARIES, summaries.as_bytes());
        }
        at
    }

    /// `push_tree` for a tree whose leaves are taken to hold one placement per item and no area.
    pub fn push_tree(&mut self, nodes: &[Node]) -> (u32, u32) {
        let leaves: Vec<NodeSummaryRecord> = nodes
            .iter()
            .filter(|n| n.count.get() & crate::rtree::LEAF != 0)
            .map(|n| NodeSummaryRecord {
                placements: U64::new(u64::from(n.count.get() & !crate::rtree::LEAF)),
                area: U64::new(0),
            })
            .collect();
        let summaries = sum_up(nodes, &leaves);
        self.push_tree_with(nodes, &summaries)
    }

    fn push_tree_nodes(&mut self, nodes: &[Node]) -> (u32, u32) {
        let first = self.tree_nodes;
        let end = u32::try_from(nodes.len())
            .ok()
            .and_then(|n| first.checked_add(n));
        let Some(end) = end else {
            self.fail("too many instance tree nodes");
            return (first, 0);
        };
        self.append(section::INSTANCE_TREES, nodes.as_bytes());
        self.tree_nodes = end;
        (first, end - first)
    }

    /// `push_tile_with_coverage` for a part without coverage grids.
    pub fn push_tile(&mut self, record: TileRecord, data: &[u8]) {
        self.push_tile_with_coverage(record, data, None, None);
    }

    /// Flushes the tile data, coverage and fine coverage section files and gives the paths of the
    /// first two, for an observer that reads parts out of them while the build goes on (see
    /// `BuildObserver::tiles_written`). They stay append-only until `publish`.
    pub(crate) fn flush_tile_files(&mut self) -> io::Result<(PathBuf, PathBuf)> {
        for kind in [section::TILE_DATA, COVERAGE_DATA, FINE_DATA] {
            self.file(kind).flush()?;
        }
        Ok((
            self.file(section::TILE_DATA).path.clone(),
            self.file(COVERAGE_DATA).path.clone(),
        ))
    }

    /// Where the next tile part's data, and its coverage grids, will be stored in their section
    /// files: the offsets a record from `push_tile_with_coverage` is given.
    pub(crate) fn tile_offsets(&mut self) -> (u64, u64) {
        (
            self.file(section::TILE_DATA).len,
            self.file(COVERAGE_DATA).len,
        )
    }

    /// Stores `data` after the previous tiles and sets the record's offset and length. `coverage`
    /// is the part's compressed coverage grids with their CRC32, and `fine` its compressed fine
    /// grids likewise.
    pub fn push_tile_with_coverage(
        &mut self,
        mut record: TileRecord,
        data: &[u8],
        coverage: Option<(&[u8], u32)>,
        fine: Option<(&[u8], u32)>,
    ) {
        let Ok(len) = u32::try_from(data.len()) else {
            self.fail("tile over 4 GiB");
            return;
        };
        record.data_offset = U64::new(self.file(section::TILE_DATA).len);
        record.data_len = U32::new(len);
        self.append(section::TILE_DATA, data);
        self.append(section::TILE_DIR, record.as_bytes());
        let entry = match coverage {
            Some((blob, crc32)) => match u32::try_from(blob.len()) {
                Ok(len) => {
                    let offset = self.file(COVERAGE_DATA).len;
                    self.append(COVERAGE_DATA, blob);
                    CoverageRecord {
                        data_offset: U64::new(offset),
                        data_len: U32::new(len),
                        crc32: U32::new(crc32),
                    }
                }
                Err(_) => {
                    self.fail("tile coverage over 4 GiB");
                    return;
                }
            },
            None => CoverageRecord {
                data_offset: U64::new(0),
                data_len: U32::new(0),
                crc32: U32::new(0),
            },
        };
        self.append(COVERAGE_DIR, entry.as_bytes());
        let entry = match fine {
            Some((blob, crc32)) => match u32::try_from(blob.len()) {
                Ok(len) => {
                    let offset = self.file(FINE_DATA).len;
                    self.append(FINE_DATA, blob);
                    CoverageRecord {
                        data_offset: U64::new(offset),
                        data_len: U32::new(len),
                        crc32: U32::new(crc32),
                    }
                }
                Err(_) => {
                    self.fail("fine tile coverage over 4 GiB");
                    return;
                }
            },
            None => CoverageRecord {
                data_offset: U64::new(0),
                data_len: U32::new(0),
                crc32: U32::new(0),
            },
        };
        self.append(FINE_DIR, entry.as_bytes());
    }

    /// Returns the index of the first record and how many were written.
    pub fn push_summaries(&mut self, records: &[TileSummaryRecord]) -> (u64, u32) {
        let first = self.summaries;
        let Ok(count) = u32::try_from(records.len()) else {
            self.fail("too many summaries for one tile");
            return (first, 0);
        };
        self.append(section::TILE_SUMMARIES, records.as_bytes());
        self.summaries += u64::from(count);
        (first, count)
    }

    /// `(text number, string id)` pairs; stored sorted by number.
    pub fn set_text_table(&mut self, entries: &[(u64, u32)]) {
        self.text_table = entries
            .iter()
            .map(|&(number, string)| TextTableRecord {
                number: U64::new(number),
                string: U32::new(string),
                pad: U32::new(0),
            })
            .collect();
        self.text_table.sort_by_key(|r| r.number.get());
    }

    /// The properties of the cell `cell` (or the file's, under `properties::FILE_PROPERTIES`), as
    /// one or more blocks. Cells come in ascending order and the file last; an empty set is not
    /// stored.
    pub fn push_properties(&mut self, cell: u32, p: &crate::properties::CellProperties) {
        if p.is_empty() {
            return;
        }
        for block in crate::properties::encode_blocks(p) {
            self.push_property_block(cell, &block);
        }
    }

    /// As [`push_properties`](Self::push_properties), for a block already encoded by
    /// `properties::encode_blocks`; a cell's blocks are pushed in their order.
    pub fn push_property_block(&mut self, cell: u32, b: &crate::properties::EncodedProperties) {
        let (data, count, raw_len, crc32) = (&b.data, b.count, b.raw_len, b.crc32);
        let Ok(data_len) = u32::try_from(data.len()) else {
            self.fail("a property block over 4 GiB");
            return;
        };
        let record = PropertyDirRecord {
            cell: U32::new(cell),
            count: U32::new(count),
            data_offset: U64::new(self.file(section::PROPERTY_DATA).len),
            data_len: U32::new(data_len),
            raw_len: U32::new(raw_len),
            crc32: U32::new(crc32),
            pad: U32::new(0),
        };
        self.append(section::PROPERTY_DATA, data);
        self.property_dir.push(record);
    }

    /// The layer names in file order, each with the id of its interned name.
    pub fn set_layer_names(&mut self, entries: &[LayerNameRecord]) {
        self.layer_names = entries.to_vec();
    }

    /// Names the top cells, which is where every walk of the hierarchy starts.
    pub fn set_tops(&mut self, ids: &[u32]) {
        self.tops = ids.to_vec();
    }

    /// Cell ids in ascending order of cell name.
    pub fn set_cells_by_name(&mut self, ids: &[u32]) {
        self.cells_by_name = ids.to_vec();
    }

    /// Sets the build's metadata section, which holds the facts no record has a field
    /// for.
    pub fn set_meta(&mut self, meta: &str) {
        self.meta = meta.to_owned();
    }

    /// Writes the finished index to `out` and syncs it; returns its length in bytes. `out` is
    /// expected to be a temporary path the caller renames into place.
    pub fn publish(mut self, header: &HeaderFields, out: &Path) -> io::Result<u64> {
        if self.strings.overflowed {
            self.fail("more than 2^32 distinct strings");
        }
        if let Some(e) = self.error.take() {
            return Err(e);
        }
        if self.child_offsets.len() > self.cells.len() + 1 {
            return Err(invalid("child counts for more cells than exist"));
        }
        let last = self.child_offsets.last().copied().unwrap_or(0);
        self.child_offsets.resize(self.cells.len() + 1, last);
        for f in &mut self.files {
            f.close()?;
        }
        let tool_version = self.strings.intern(&header.tool_version);
        let table_len = ALL_KINDS.len() as u64 * std::mem::size_of::<SectionEntry>() as u64;
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(out)?;
        // The move below writes past the end of the file; keep the gaps unallocated on NTFS. If
        // the file system cannot, the gaps are allocated and the build holds a section more.
        let _ = crate::sparse::mark_sparse(&file);
        let mut pos = u64::from(HEADER_LEN) + table_len;
        write_at(&mut file, 0, &vec![0u8; pos as usize])?;
        self.meter.add(pos);

        // Each file-backed section is moved into the index from its tail, truncating the
        // section file as it goes, so that the two never hold more than a chunk of the same
        // bytes at once and the build does not need disk for the data twice. The section's place
        // is known beforehand (every length is), and the gaps a tail-first copy leaves read as
        // zeros until they are filled. The index file's length therefore runs ahead of what it
        // holds: count its allocated blocks, not its length, when sampling the disk.
        let mut entries = Vec::with_capacity(ALL_KINDS.len());
        for kind in ALL_KINDS {
            self.check_cancel()?;
            let pad = pos.next_multiple_of(SECTION_ALIGN) - pos;
            if pad > 0 {
                write_at(
                    &mut file,
                    pos,
                    &[0u8; SECTION_ALIGN as usize][..pad as usize],
                )?;
                self.meter.add(pad);
                pos += pad;
            }
            let (prefix, parts) = self.section_parts(kind);
            let mut hasher = crc32fast::Hasher::new();
            hasher.update(&prefix);
            write_at(&mut file, pos, &prefix)?;
            self.meter.add(prefix.len() as u64);
            let mut at = pos + prefix.len() as u64;
            for part in parts {
                hasher.combine(&self.file(part).crc);
                at += self.move_file(part, &mut file, at)?;
            }
            let len = at - pos;
            let checked = len < CRC_AT_OPEN_LIMIT;
            entries.push(SectionEntry {
                kind: U32::new(kind),
                flags: U32::new(if checked { SECTION_CHECK_CRC } else { 0 }),
                offset: U64::new(pos),
                len: U64::new(len),
                crc32: U32::new(if checked { hasher.finalize() } else { 0 }),
                pad: U32::new(0),
            });
            pos = at;
        }
        file.set_len(pos)?;

        let h = Header {
            magic: MAGIC,
            format_version: U32::new(FORMAT_VERSION),
            header_len: U32::new(HEADER_LEN),
            source_kind: header.source_kind as u8,
            source_flags: [
                (SOURCE_STRICT, header.strict),
                (SOURCE_CBLOCK, header.cblock),
                (SOURCE_GZIP, header.gzip),
                (SOURCE_TILE_ALL, header.tile_all),
            ]
            .iter()
            .fold(0, |acc, &(bit, on)| if on { acc | bit } else { acc }),
            reserved: [0; 6],
            source_len: U64::new(header.source_len),
            source_mtime_ns: U64::new(header.source_mtime_ns),
            source_hash: header.source_hash,
            meters_per_dbu: F64::new(header.meters_per_dbu),
            user_units_per_dbu: F64::new(header.user_units_per_dbu),
            section_table_offset: U64::new(u64::from(HEADER_LEN)),
            section_count: U32::new(ALL_KINDS.len() as u32),
            tool_version: U32::new(tool_version),
            build_unix_secs: U64::new(header.build_unix_secs),
            header_crc32: U32::new(0),
            untiled_record_decoded: U64::new(header.untiled_record_decoded),
            untiled_cell_decoded: U64::new(header.untiled_cell_decoded),
            pad: [0; 12],
        };
        let mut h = h;
        let crc_at = std::mem::offset_of!(Header, header_crc32);
        h.header_crc32 = U32::new(crc32fast::hash(&h.as_bytes()[..crc_at]));

        write_at(&mut file, 0, h.as_bytes())?;
        file.write_all(entries.as_bytes())?;
        file.sync_all()?;
        Ok(pos)
    }

    /// What a section holds: bytes of its own held in memory, then the section files whose
    /// contents follow them.
    fn section_parts(&self, kind: u32) -> (Cow<'_, [u8]>, Vec<u32>) {
        match kind {
            section::STRINGS => (Cow::Owned(self.strings.encode()), vec![]),
            section::CELLS => (Cow::Borrowed(self.cells.as_bytes()), vec![]),
            section::TEXT_TABLE => (Cow::Borrowed(self.text_table.as_bytes()), vec![]),
            section::LAYERS => (Cow::Borrowed(self.layers.as_bytes()), vec![]),
            section::LAYER_NAMES => (Cow::Borrowed(self.layer_names.as_bytes()), vec![]),
            section::PROPERTY_DIR => (Cow::Borrowed(self.property_dir.as_bytes()), vec![]),
            section::TOPS => (Cow::Owned(le_u32s(&self.tops)), vec![]),
            section::CELLS_BY_NAME => (Cow::Owned(le_u32s(&self.cells_by_name)), vec![]),
            section::META => (Cow::Borrowed(self.meta.as_bytes()), vec![]),
            section::CHILD_COUNTS => {
                // One varint length per cell; the offsets are their running sums.
                let mut table = Vec::with_capacity(self.child_offsets.len());
                for w in self.child_offsets.windows(2) {
                    crate::varint::put_uvarint(&mut table, w[1] - w[0]);
                }
                (Cow::Owned(table), vec![kind])
            }
            section::TILE_COVERAGE => (Cow::Borrowed(&[]), vec![COVERAGE_DIR, COVERAGE_DATA]),
            section::TILE_FINE_COVERAGE => (Cow::Borrowed(&[]), vec![FINE_DIR, FINE_DATA]),
            _ => (Cow::Borrowed(&[]), vec![kind]),
        }
    }

    /// Moves the section file of `kind` to `at` in `out`, tail first, and deletes it; returns its
    /// length.
    fn move_file(&mut self, kind: u32, out: &mut File, at: u64) -> io::Result<u64> {
        let meter = self.meter.clone();
        let cancel = self.cancel.clone();
        let f = self.file(kind);
        let mut src = OpenOptions::new().read(true).write(true).open(&f.path)?;
        if src.metadata()?.len() != f.len {
            return Err(io::Error::other("section file changed while publishing"));
        }
        let mut buf = vec![0u8; COPY_CHUNK];
        let mut left = f.len;
        while left > 0 {
            check_flag(cancel.as_ref())?;
            let n = left.min(COPY_CHUNK as u64);
            let start = left - n;
            src.seek(SeekFrom::Start(start))?;
            src.read_exact(&mut buf[..n as usize])?;
            write_at(out, at + start, &buf[..n as usize])?;
            meter.add(n);
            src.set_len(start)?;
            meter.sub(n);
            left = start;
        }
        drop(src);
        let _ = std::fs::remove_file(&f.path);
        Ok(f.len)
    }
}

fn le_u32s(v: &[u32]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_le_bytes()).collect()
}
