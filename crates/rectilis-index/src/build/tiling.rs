// SPDX-License-Identifier: MIT OR Apache-2.0
//! Phase 5: a cell's shapes and texts as compressed tiles of a loose quadtree.
//!
//! Each shape goes to the tile `tile_level_for` picks for its expanded box. Records queue in one
//! buffer, with a sort-index entry each, within the cell's share of the budget. A full queue is
//! written as a run sorted stably by tile; at cell end the runs are merged (oldest first among
//! equal tiles, 64 at a time) and each tile's records, in arrival order, stream into one
//! [`TileEncoder`] that closes a part whenever its raw stream reaches `part_raw` (a shape too big
//! to share a part gets its own). Memory therefore does not depend on the number of tiles or
//! records, and what is written depends on the records alone, not on how often they spilled or on
//! how many threads ran.
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::io::{self, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, SyncSender, channel, sync_channel};
use std::thread::JoinHandle;

use flate2::Compression;
use flate2::read::DeflateDecoder;
use flate2::write::DeflateEncoder;

use rectilis_geom::{Point, Rect};

use super::scan::CellScan;
use super::segments::{SegCursor, SegReader, SegSet, SegWriter};
use super::{Ctx, check_cancel};
use crate::blocks::{MAX_BLOCK_RAW, MAX_LONE_FOOTPRINT, MAX_REP_OFFSETS};
use crate::disk::DiskMeter;
use crate::error::IndexError;
use crate::model::{CancelFlag, Geometry, LayerKey, PropertyRef, Rep, Shape, TextItem, rep_bbox};
use crate::source::{CellName, SourceEvent, TextRaw};
use crate::tiles::{
    EncodedCoverage, EncodedTile, TileEncoder, TileKey, TileSummary, decoded_of, loose_tile_bounds,
    put_rep_body, read_rep_body, tile_level_for,
};
use crate::varint::{ByteReader, put_svarint, put_uvarint};
use crate::writer::StringInterner;

type Result<T> = std::result::Result<T, IndexError>;

/// A cell's output stays in memory up to this size, then moves to a file.
const MEM_LIMIT: usize = 256 << 10;

/// Resolves a text's string to the id it has in the string table.
pub(super) struct TextIds<'a> {
    pub strings: &'a StringInterner,
    pub numbers: &'a HashMap<u64, u32>,
}

impl TextIds<'_> {
    /// The length of the string with id `id`.
    fn len_of(&self, id: u32) -> usize {
        self.strings.len_of(id)
    }

    fn id(&self, s: &CellName) -> Result<u32> {
        let found = match s {
            CellName::Name(s) => self.strings.lookup(s),
            CellName::Number(n) => self.numbers.get(n).copied(),
        };
        found.ok_or_else(|| {
            IndexError::Unsupported("a text names a string the source does not define".to_string())
        })
    }
}

type Key = (u8, u32, u32);

fn append_ext(path: &Path, ext: &str) -> PathBuf {
    let mut p = path.as_os_str().to_owned();
    p.push(ext);
    p.into()
}

pub(super) struct PartMeta {
    /// `(level, ty, tx)`.
    pub key: Key,
    pub part: u32,
    pub offset: u64,
    pub len: u32,
    pub raw_len: u32,
    /// What decoding the part takes; see `EncodedTile::footprint`.
    pub footprint: u64,
    pub crc32: u32,
    pub shapes: u32,
    pub texts: u32,
    pub summaries: Vec<TileSummary>,
    /// Where the part's compressed coverage grids are in `TiledCell::cov`; `coverage_len` is 0
    /// when it has none.
    pub coverage_offset: u64,
    pub coverage_len: u32,
    pub coverage_crc32: u32,
    /// The same for the part's fine grids, which follow its coverage grids in `TiledCell::cov`.
    pub fine_offset: u64,
    pub fine_len: u32,
    pub fine_crc32: u32,
}

pub(super) enum TileData {
    Mem(Vec<u8>),
    File(SegSet),
}

pub(super) enum TileReader<'a> {
    Mem(&'a [u8]),
    File(SegCursor<'a>),
}

impl TileData {
    /// A reader of the ranges of the output. A file's segments are deleted as the reads pass
    /// them, so the ranges must be asked for in ascending order of offset.
    pub fn reader(&self) -> Result<TileReader<'_>> {
        Ok(match self {
            TileData::Mem(v) => TileReader::Mem(v),
            TileData::File(set) => TileReader::File(SegCursor::new(set)),
        })
    }
}

impl TileReader<'_> {
    pub fn read(&mut self, offset: u64, len: u32) -> Result<Vec<u8>> {
        match self {
            TileReader::Mem(v) => v
                .get(offset as usize..offset as usize + len as usize)
                .map(<[u8]>::to_vec)
                .ok_or(IndexError::Corrupt {
                    what: "tile output range",
                    offset,
                }),
            TileReader::File(c) => Ok(c.read(offset, len)?),
        }
    }
}

struct PartSink {
    mem: Vec<u8>,
    file: Option<SegWriter>,
    base: PathBuf,
    meter: Arc<DiskMeter>,
    len: u64,
}

impl PartSink {
    fn new(base: PathBuf, meter: Arc<DiskMeter>) -> PartSink {
        PartSink {
            mem: Vec::new(),
            file: None,
            base,
            meter,
            len: 0,
        }
    }

    fn append(&mut self, data: &[u8]) -> Result<u64> {
        let at = self.len;
        if self.file.is_none() && self.mem.len() + data.len() > MEM_LIMIT {
            let mut f = SegWriter::new(self.base.clone(), self.meter.clone(), false);
            f.write_all(&self.mem)?;
            self.mem = Vec::new();
            self.file = Some(f);
        }
        match &mut self.file {
            Some(f) => f.write_all(data)?,
            None => self.mem.extend_from_slice(data),
        }
        self.len += data.len() as u64;
        Ok(at)
    }

    fn finish(self) -> Result<TileData> {
        match self.file {
            Some(f) => Ok(TileData::File(f.finish()?)),
            None => Ok(TileData::Mem(self.mem)),
        }
    }
}

/// A cell's tiles, ready to write. `parts` is the one thing that is not charged to the cell's
/// share: it holds one entry (about 100 bytes plus 32 per layer the part holds) per part, so it is
/// bounded by the distinct tiles (at most `4^max_tile_levels`, 1.4 million at the default of 10)
/// plus one part per `part_raw` bytes of records, whatever the number of records.
///
/// The merge of a cell's runs holds one more thing the share does not cover: up to `FAN_IN` run
/// decoders (a miniz inflate state, flate2's 32 KiB input buffer and a 16 KiB `BufReader`, about 90
/// to 100 KB each) and the encoder of a merged run, so about 6.5 MB for a cell in a merge. Measured
/// on flat-1g, the peak heap was 10.7 MB against 8.8 MB before at the 64 MiB budget and 47.0 MB
/// against 48.5 MB at 2 GiB; at most `workers` cells merge at once. A pass of intermediate merges
/// runs up to `MERGE_JOBS` groups at once when the cell's share allows (`MERGE_JOB_SHARE` each),
/// which multiplies that by the number running. A run's pipe holds a piece past `RUN_CHUNK` by up to one record, so with very large records it exceeds `RUN_PIPE_BYTES` by about four times the largest record. While the runs are merged the queue's memory is
/// freed and a helper holds up to `FINISH_AHEAD` parts (each up to about 10 MiB of records) that
/// are being compressed; the build counts them as parts in flight.
pub(super) struct TiledCell {
    pub root: Point,
    pub log2_side: u8,
    pub leaf_level: u8,
    /// Sorted by `(level, ty, tx, part)`.
    pub parts: Vec<PartMeta>,
    pub data: TileData,
    /// The parts' coverage grids and fine grids.
    pub cov: TileData,
    /// A shape too large for any block: the cell cannot be tiled.
    pub oversize: bool,
    /// The most bytes the tile queue held at once.
    pub peak_bytes: u64,
}

/// The root square: the cell's own box grown to a power-of-two side anchored at its minimum.
pub(super) fn tile_root(own: Option<Rect>) -> (Point, u8) {
    let Some(b) = own else {
        return (Point::new(0, 0), 0);
    };
    let w = i128::from(b.max.x) - i128::from(b.min.x);
    let h = i128::from(b.max.y) - i128::from(b.min.y);
    let side = (w.max(h) + 1) as u128;
    let log2 = if side <= 1 {
        0
    } else {
        128 - (side - 1).leading_zeros()
    };
    (b.min, log2 as u8)
}

/// `ceil(log4(leaves wanted))`, at most `max_levels` and 31, where a leaf should hold no more than
/// `leaf_target_raw_bytes` of raw tile data and no more than `leaf_target_shapes` shapes. Both
/// come from the scan, so the level does not depend on the thread count or the budget.
pub(super) fn leaf_level(cell: &CellScan, tiles: &TileParams) -> u8 {
    let wanted = cell
        .shape_records
        .div_ceil(tiles.leaf_target_shapes.max(1))
        .max(
            cell.tile_raw_bytes
                .div_ceil(tiles.leaf_target_raw_bytes.max(1)),
        );
    let cap = tiles.max_tile_levels.min(31);
    let (mut level, mut reach) = (0u8, 1u64);
    while reach < wanted && level < cap {
        reach = reach.saturating_mul(4);
        level += 1;
    }
    level
}

/// A tile's record as it is queued and spilled: a tag byte (0
/// shape, 1 text), the layer and datatype, then for a shape its geometry (0 rectangle with its
/// minimum corner and the offset to its maximum as zigzag varints, 1 polygon with a count and
/// each vertex as the zigzag offset from the one before, the first from the origin) and a
/// repetition flag and body; for a text its string id, position and repetition.
fn put_rep_opt(out: &mut Vec<u8>, rep: Option<&Rep>) {
    match rep {
        None => out.push(0),
        Some(r @ Rep::Grid { .. }) => {
            out.push(1);
            put_rep_body(out, r);
        }
        Some(r @ Rep::Explicit(_)) => {
            out.push(2);
            put_rep_body(out, r);
        }
    }
}

fn put_pair(out: &mut Vec<u8>, p: Point) {
    put_svarint(out, p.x);
    put_svarint(out, p.y);
}

/// `to` as its (wrapping) difference from `from`: neighbouring vertices are close, so the
/// varints are short.
fn put_delta(out: &mut Vec<u8>, from: Point, to: Point) {
    put_svarint(out, to.x.wrapping_sub(from.x));
    put_svarint(out, to.y.wrapping_sub(from.y));
}

fn put_shape_record(out: &mut Vec<u8>, s: &Shape) {
    out.push(0);
    put_uvarint(out, s.key.layer);
    put_uvarint(out, s.key.datatype);
    match &s.geometry {
        Geometry::Rect(r) => {
            out.push(0);
            put_pair(out, r.min);
            put_delta(out, r.min, r.max);
        }
        Geometry::Polygon(points) => {
            out.push(1);
            put_uvarint(out, points.len() as u64);
            let mut prev = Point::new(0, 0);
            for p in points {
                put_delta(out, prev, *p);
                prev = *p;
            }
        }
    }
    put_rep_opt(out, s.rep.as_ref());
    put_ref_opt(out, s.properties);
}

fn put_text_record(out: &mut Vec<u8>, t: &TextRaw, id: u32) {
    out.push(1);
    put_uvarint(out, t.key.layer);
    put_uvarint(out, t.key.datatype);
    put_uvarint(out, u64::from(id));
    put_pair(out, t.at);
    put_rep_opt(out, t.rep.as_ref());
    put_ref_opt(out, t.properties);
}

/// A `PropertyRef` plus one, 0 for none.
fn put_ref_opt(out: &mut Vec<u8>, r: Option<PropertyRef>) {
    put_uvarint(out, r.map_or(0, |r| u64::from(r.0) + 1));
}

fn read_ref_opt(r: &mut ByteReader) -> Result<Option<PropertyRef>> {
    match r.uvarint()? {
        0 => Ok(None),
        n => u32::try_from(n - 1)
            .map(|n| Some(PropertyRef(n)))
            .map_err(|_| r.corrupt("spilled property reference")),
    }
}

enum Record {
    Shape(Shape),
    Text(TextItem, u32),
}

fn read_pair(r: &mut ByteReader) -> Result<Point> {
    Ok(Point::new(r.svarint()?, r.svarint()?))
}

fn read_delta(r: &mut ByteReader, from: Point) -> Result<Point> {
    Ok(Point::new(
        from.x.wrapping_add(r.svarint()?),
        from.y.wrapping_add(r.svarint()?),
    ))
}

/// Reads a repetition the build spilled itself, so nothing here is untrusted and no budget is
/// kept.
fn read_rep_opt(r: &mut ByteReader) -> Result<Option<Rep>> {
    let mut unbounded = u64::MAX;
    Ok(match r.u8()? {
        0 => None,
        1 => Some(read_rep_body(r, false, &mut unbounded)?),
        2 => Some(read_rep_body(r, true, &mut unbounded)?),
        _ => return Err(r.corrupt("spilled repetition kind")),
    })
}

fn read_record(r: &mut ByteReader) -> Result<Record> {
    let tag = r.u8()?;
    let key = LayerKey {
        layer: r.uvarint()?,
        datatype: r.uvarint()?,
    };
    match tag {
        0 => {
            let geometry = match r.u8()? {
                0 => {
                    let min = read_pair(r)?;
                    Geometry::Rect(Rect {
                        min,
                        max: read_delta(r, min)?,
                    })
                }
                1 => {
                    let n = r.count()?;
                    let mut points = Vec::with_capacity(n.min(1 << 16));
                    let mut prev = Point::new(0, 0);
                    for _ in 0..n {
                        prev = read_delta(r, prev)?;
                        points.push(prev);
                    }
                    Geometry::Polygon(points)
                }
                _ => return Err(r.corrupt("spilled geometry kind")),
            };
            let rep = read_rep_opt(r)?;
            Ok(Record::Shape(Shape {
                key,
                geometry,
                rep,
                properties: read_ref_opt(r)?,
            }))
        }
        1 => {
            let id = u32::try_from(r.uvarint()?).map_err(|_| r.corrupt("spilled string id"))?;
            let at = read_pair(r)?;
            let rep = read_rep_opt(r)?;
            Ok(Record::Text(
                TextItem {
                    key,
                    string: String::new(),
                    at,
                    rep,
                    properties: read_ref_opt(r)?,
                },
                id,
            ))
        }
        _ => Err(r.corrupt("spilled record tag")),
    }
}

/// Bytes charged to the buffer for each record's entry in the sort index.
const ENTRY_COST: u64 = std::mem::size_of::<(Key, usize, usize)>() as u64;
/// Runs merged at once; more are merged in passes, consecutive runs first, so order holds.
const FAN_IN: usize = 64;
/// Groups of runs one cell merges at once in a pass, and the share a cell needs for each of them
/// (about 7 MB of decoders and pieces, see `TiledCell`) before it is given another.
const MERGE_JOBS: u64 = 4;
const MERGE_JOB_SHARE: u64 = 8 << 20;

/// One sorted run on disk: a DEFLATE stream (fastest level) of records, each a varint
/// `len << 1 | new_key`, the key's 9 bytes when it is not the previous record's, and `len` bytes
/// of body. Ascending by key and, within a key, in the order the records arrived. The stream is
/// kept as segments that its reader deletes as it goes.
struct Run {
    set: SegSet,
}

/// Records are gathered to this many bytes before they go to the compressor, which clears an
/// output buffer on every call.
const RUN_CHUNK: usize = 64 << 10;

/// Pieces a run's compressor may hold ahead of the thread that fills it: the bound of the
/// channel, plus the one being compressed and the one being gathered.
const RUN_PIPE_PIECES: usize = 2;
/// Memory a run being written holds besides the records it was started from: the pieces in
/// flight, each a chunk and the one record that took it past the chunk. Charged to the cell's
/// share, so that a cell stays within it while it spills.
const RUN_PIPE_BYTES: u64 = (RUN_PIPE_PIECES as u64 + 2) * (RUN_CHUNK as u64 + 4096);

/// Writes a run. The records are gathered into pieces of `RUN_CHUNK` and a helper thread
/// compresses them, so that the thread that tiles does not wait on DEFLATE; the bounded channel
/// keeps the memory constant. The stream is the same bytes a single thread would write.
struct RunWriter {
    pieces: Option<SyncSender<Vec<u8>>>,
    worker: Option<JoinHandle<io::Result<SegSet>>>,
    prev: Option<Key>,
    /// Records not yet handed over.
    pending: Vec<u8>,
    /// Looked at each time a piece goes to the compressor.
    cancel: Option<CancelFlag>,
}

impl RunWriter {
    fn create(
        base: PathBuf,
        meter: Arc<DiskMeter>,
        cancel: Option<CancelFlag>,
    ) -> Result<RunWriter> {
        let (tx, rx) = sync_channel::<Vec<u8>>(RUN_PIPE_PIECES);
        let worker = std::thread::Builder::new()
            .name("rectilis-run".into())
            .spawn(move || {
                let mut enc =
                    DeflateEncoder::new(SegWriter::new(base, meter, true), Compression::fast());
                // On an error the receiver is dropped, which fails the next send.
                for piece in rx {
                    enc.write_all(&piece)?;
                }
                enc.finish()?.finish()
            })?;
        Ok(RunWriter {
            pieces: Some(tx),
            worker: Some(worker),
            prev: None,
            pending: Vec::with_capacity(RUN_CHUNK + 4096),
            cancel,
        })
    }

    fn put(&mut self, key: Key, body: &[u8]) -> Result<()> {
        let new = self.prev != Some(key);
        put_uvarint(&mut self.pending, (body.len() as u64) << 1 | u64::from(new));
        if new {
            self.pending.extend_from_slice(&key_bytes(key));
            self.prev = Some(key);
        }
        self.pending.extend_from_slice(body);
        if self.pending.len() >= RUN_CHUNK {
            self.hand_over()?;
        }
        Ok(())
    }

    /// Sends the gathered records to the compressor; waits while it is two pieces behind.
    fn hand_over(&mut self) -> Result<()> {
        check_cancel(self.cancel.as_ref())?;
        let piece = std::mem::replace(&mut self.pending, Vec::with_capacity(RUN_CHUNK + 4096));
        let sent = self
            .pieces
            .as_ref()
            .is_some_and(|tx| tx.send(piece).is_ok());
        if sent {
            Ok(())
        } else {
            // The compressor stopped: its error says why.
            Err(self.join().map_or_else(Into::into, |_| gone()))
        }
    }

    fn join(&mut self) -> io::Result<SegSet> {
        self.pieces = None;
        match self.worker.take().map(JoinHandle::join) {
            Some(Ok(done)) => done,
            Some(Err(_)) => Err(io::Error::other("a run compressor panicked")),
            None => Err(io::Error::other("a run was finished twice")),
        }
    }

    fn finish(mut self) -> Result<Run> {
        if !self.pending.is_empty() {
            self.hand_over()?;
        }
        Ok(Run { set: self.join()? })
    }
}

impl Drop for RunWriter {
    /// A writer dropped on an error path still waits for its thread, so that none writes into a
    /// work directory that is being removed.
    fn drop(&mut self) {
        self.pieces = None;
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn gone() -> IndexError {
    io::Error::other("a run compressor stopped").into()
}

struct RunReader {
    input: BufReader<DeflateDecoder<SegReader>>,
    key: Key,
    body: Vec<u8>,
    live: bool,
}

fn key_bytes(k: Key) -> [u8; 9] {
    let mut b = [0u8; 9];
    b[0] = k.0;
    b[1..5].copy_from_slice(&k.1.to_le_bytes());
    b[5..9].copy_from_slice(&k.2.to_le_bytes());
    b
}

fn cut_short() -> IndexError {
    IndexError::Unsupported("a tile spill file was cut short".to_string())
}

impl RunReader {
    fn open(run: Run) -> Result<RunReader> {
        let mut r = RunReader {
            input: BufReader::with_capacity(16 << 10, DeflateDecoder::new(SegReader::new(run.set))),
            key: (0, 0, 0),
            body: Vec::new(),
            live: true,
        };
        r.advance()?;
        Ok(r)
    }

    /// The record head's varint, or `None` at the end of the run.
    fn head(&mut self) -> Result<Option<u64>> {
        let (mut v, mut shift) = (0u64, 0u32);
        loop {
            let mut b = [0u8; 1];
            if self.input.read(&mut b)? == 0 {
                return if shift == 0 {
                    Ok(None)
                } else {
                    Err(cut_short())
                };
            }
            if shift == 63 && b[0] > 1 {
                return Err(cut_short());
            }
            v |= u64::from(b[0] & 0x7f) << shift;
            if b[0] & 0x80 == 0 {
                return Ok(Some(v));
            }
            shift += 7;
            if shift > 63 {
                return Err(cut_short());
            }
        }
    }

    fn advance(&mut self) -> Result<()> {
        let Some(head) = self.head()? else {
            self.live = false;
            return Ok(());
        };
        if head & 1 == 1 {
            let mut k = [0u8; 9];
            self.input.read_exact(&mut k).map_err(|_| cut_short())?;
            self.key = (
                k[0],
                u32::from_le_bytes(k[1..5].try_into().expect("4 bytes")),
                u32::from_le_bytes(k[5..9].try_into().expect("4 bytes")),
            );
        }
        let len = usize::try_from(head >> 1)
            .map_err(|_| IndexError::Unsupported("a tile spill record is too large".to_string()))?;
        self.body.resize(len, 0);
        self.input
            .read_exact(&mut self.body)
            .map_err(|_| cut_short())?;
        Ok(())
    }
}

/// Merges runs (given oldest first) into one stream ordered by key, oldest first among equal
/// keys, handing each record to `f`. Each run's segments are deleted as it is read.
///
/// Once `cancel` is set the merge ends with `Cancelled` (it is looked at every 1,024 records).
fn merge(
    runs: Vec<Run>,
    f: &mut dyn FnMut(Key, &[u8]) -> Result<()>,
    cancel: Option<&CancelFlag>,
) -> Result<()> {
    let mut readers = runs
        .into_iter()
        .map(RunReader::open)
        .collect::<Result<Vec<_>>>()?;
    let mut heap: BinaryHeap<Reverse<(Key, usize)>> = readers
        .iter()
        .enumerate()
        .filter(|(_, r)| r.live)
        .map(|(i, r)| Reverse((r.key, i)))
        .collect();
    let mut records = 0u32;
    while let Some(Reverse((key, i))) = heap.pop() {
        records = records.wrapping_add(1);
        if records.is_multiple_of(1_024) {
            check_cancel(cancel)?;
        }
        f(key, &readers[i].body)?;
        readers[i].advance()?;
        if readers[i].live {
            heap.push(Reverse((readers[i].key, i)));
        }
    }
    Ok(())
}

/// `merge`, with the merging (inflating the runs and ordering their records) on a helper thread
/// and `f` on this one. Records cross in batches of about `RUN_CHUNK` bytes over a bounded
/// channel, so the memory held is constant (`RUN_PIPE_BYTES`), and `f` sees the same records in
/// the same order.
fn merge_ahead(
    runs: Vec<Run>,
    f: &mut dyn FnMut(Key, &[u8]) -> Result<()>,
    cancel: Option<&CancelFlag>,
) -> Result<()> {
    let (tx, rx) = sync_channel::<Vec<u8>>(RUN_PIPE_PIECES);
    let flag = cancel.cloned();
    let worker = std::thread::Builder::new()
        .name("rectilis-merge".into())
        .spawn(move || {
            let mut batch = Vec::with_capacity(RUN_CHUNK + 4096);
            let mut gone = false;
            merge(
                runs,
                &mut |key, body| {
                    batch.extend_from_slice(&key_bytes(key));
                    batch.extend_from_slice(&(body.len() as u64).to_le_bytes());
                    batch.extend_from_slice(body);
                    if batch.len() >= RUN_CHUNK {
                        let full =
                            std::mem::replace(&mut batch, Vec::with_capacity(RUN_CHUNK + 4096));
                        gone = tx.send(full).is_err();
                    }
                    if gone { Err(stopped()) } else { Ok(()) }
                },
                flag.as_ref(),
            )?;
            if !batch.is_empty() {
                // If `f` stopped, the error is `f`'s and this send is for nobody.
                let _ = tx.send(batch);
            }
            Ok(())
        })?;
    let mut result = Ok(());
    'batches: for batch in &rx {
        let mut at = 0;
        while at < batch.len() {
            let key = key_of(&batch[at..at + 9]);
            let len =
                u64::from_le_bytes(batch[at + 9..at + 17].try_into().expect("8 bytes")) as usize;
            let body = &batch[at + 17..at + 17 + len];
            if let Err(e) = f(key, body) {
                result = Err(e);
                break 'batches;
            }
            at += 17 + len;
        }
    }
    // Dropping the receiver releases a producer that is waiting to send.
    drop(rx);
    let merged = worker
        .join()
        .unwrap_or_else(|_| Err(io::Error::other("a run merger panicked").into()));
    // `f`'s own error comes first; a merger that only stopped because `f` did says nothing more.
    result.and(merged)
}

/// Merges each group of runs into its writer's run, all at once; the runs come back in the order
/// of the groups.
fn merge_groups(
    groups: Vec<Vec<Run>>,
    outs: Vec<RunWriter>,
    cancel: Option<&CancelFlag>,
) -> Result<Vec<Run>> {
    std::thread::scope(|scope| {
        let handles: Vec<_> = groups
            .into_iter()
            .zip(outs)
            .map(|(group, mut out)| {
                std::thread::Builder::new()
                    .name("rectilis-group".into())
                    .spawn_scoped(scope, move || -> Result<Run> {
                        merge_ahead(group, &mut |k, body| out.put(k, body), cancel)?;
                        out.finish()
                    })
            })
            .collect();
        // A thread that could not start is an error; the ones that did are joined by the scope.
        let done: Vec<Result<Run>> = handles
            .into_iter()
            .map(|h| match h {
                Ok(h) => h
                    .join()
                    .unwrap_or_else(|_| Err(io::Error::other("a run merger panicked").into())),
                Err(e) => Err(e.into()),
            })
            .collect();
        done.into_iter().collect()
    })
}

fn stopped() -> IndexError {
    io::Error::other("the consumer of a merge stopped").into()
}

fn key_of(b: &[u8]) -> Key {
    (
        b[0],
        u32::from_le_bytes(b[1..5].try_into().expect("4 bytes")),
        u32::from_le_bytes(b[5..9].try_into().expect("4 bytes")),
    )
}

/// What `TileEncoder::finish_all` returns.
type Finished = (
    EncodedTile,
    Option<EncodedCoverage>,
    Option<EncodedCoverage>,
);

/// Parts a cell may have out with its helper at once: one being compressed and one waiting. The
/// build counts them with the cell's parts in flight (`FINISH_AHEAD` more than the one it is
/// building).
pub(super) const FINISH_AHEAD: usize = 2;

/// Compresses tile parts on a helper thread while the tiling thread goes on with the next, so that
/// a cell whose records come back from sorted runs does not tile and DEFLATE one after the other.
/// Parts come back in the order they went.
struct Finisher {
    work: Option<SyncSender<(Key, u32, TileEncoder)>>,
    done: Receiver<(Key, u32, Finished)>,
    worker: Option<JoinHandle<()>>,
    /// Parts sent and not yet taken back.
    out: usize,
    cancel: Option<CancelFlag>,
}

impl Finisher {
    /// A helper that stops taking parts once `cancel` is set; what is asked of it after that
    /// fails with `Cancelled`.
    fn start(cancel: Option<CancelFlag>) -> Result<Finisher> {
        let stop = cancel.clone();
        let (work, jobs) = sync_channel::<(Key, u32, TileEncoder)>(FINISH_AHEAD);
        let (back, done) = channel();
        let worker = std::thread::Builder::new()
            .name("rectilis-part".into())
            .spawn(move || {
                for (k, part, enc) in jobs {
                    if stop.as_ref().is_some_and(CancelFlag::is_cancelled) {
                        break;
                    }
                    if back.send((k, part, enc.finish_all())).is_err() {
                        break;
                    }
                }
            })?;
        Ok(Finisher {
            work: Some(work),
            done,
            worker: Some(worker),
            out: 0,
            cancel,
        })
    }

    fn send(&mut self, k: Key, part: u32, enc: TileEncoder) -> Result<()> {
        check_cancel(self.cancel.as_ref())?;
        let sent = self
            .work
            .as_ref()
            .is_some_and(|w| w.send((k, part, enc)).is_ok());
        if !sent {
            return Err(io::Error::other("a tile part compressor stopped").into());
        }
        self.out += 1;
        Ok(())
    }

    /// The oldest part sent, waiting for it.
    fn take(&mut self) -> Result<(Key, u32, Finished)> {
        let got = self.done.recv().map_err(|_| {
            // The helper stops on a cancel, and that is not a failure of its own.
            if self.cancel.as_ref().is_some_and(CancelFlag::is_cancelled) {
                IndexError::Cancelled
            } else {
                io::Error::other("a tile part compressor stopped").into()
            }
        })?;
        self.out -= 1;
        Ok(got)
    }
}

impl Drop for Finisher {
    fn drop(&mut self) {
        self.work = None;
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

struct Tiler<'a> {
    root: Point,
    log2_side: u8,
    leaf_level: u8,
    ids: &'a TextIds<'a>,
    label: String,
    /// Records in arrival order, and `(tile, start, length)` for each.
    buf: Vec<u8>,
    index: Vec<(Key, usize, usize)>,
    scratch: Vec<u8>,
    runs: Vec<Run>,
    run_base: PathBuf,
    /// Runs started so far, to name the next.
    run_seq: usize,
    meter: Arc<DiskMeter>,
    share: u64,
    peak: u64,
    part_raw: u64,
    sink: PartSink,
    cov_sink: PartSink,
    parts: Vec<PartMeta>,
    oversize: bool,
    /// While the runs are merged: the helper that compresses the parts.
    ahead: Option<Finisher>,
    merge_jobs: usize,
    /// The build's cancel flag, looked at every `TICKS` records and at each run, merge and part.
    cancel: Option<CancelFlag>,
    ticks: u32,
}

/// Records a tiler handles between looks at the cancel flag.
const TICKS: u32 = 4_096;

fn shape_estimate(s: &Shape) -> u64 {
    let g = match &s.geometry {
        Geometry::Rect(_) => 48,
        Geometry::Polygon(p) => 16 + 20 * p.len() as u64,
    };
    g + rep_estimate(s.rep.as_ref())
}

fn rep_estimate(r: Option<&Rep>) -> u64 {
    match r {
        None => 0,
        Some(Rep::Grid { .. }) => 64,
        Some(Rep::Explicit(o)) => 16 + 20 * o.len() as u64,
    }
}

impl<'a> Tiler<'a> {
    fn new(
        cell: &CellScan,
        label: String,
        ids: &'a TextIds<'a>,
        tiles: &TileParams,
        out: PathBuf,
        meter: Arc<DiskMeter>,
        cancel: Option<CancelFlag>,
    ) -> Tiler<'a> {
        let (root, log2_side) = tile_root(cell.own_bbox);
        Tiler {
            root,
            log2_side,
            leaf_level: leaf_level(cell, tiles),
            ids,
            label,
            buf: Vec::new(),
            index: Vec::new(),
            scratch: Vec::new(),
            runs: Vec::new(),
            run_base: out.clone(),
            run_seq: 0,
            share: tiles.share,
            peak: 0,
            part_raw: tiles.part_raw,
            cov_sink: PartSink::new(append_ext(&out, ".cov"), meter.clone()),
            sink: PartSink::new(out, meter.clone()),
            meter,
            parts: Vec::new(),
            oversize: false,
            ahead: None,
            merge_jobs: tiles.merge_jobs,
            cancel,
            ticks: 0,
        }
    }

    /// Counts a record and looks at the cancel flag now and then.
    fn tick(&mut self) -> Result<()> {
        self.ticks += 1;
        if self.ticks >= TICKS {
            self.ticks = 0;
            check_cancel(self.cancel.as_ref())?;
        }
        Ok(())
    }

    fn overflow(&self) -> IndexError {
        IndexError::CoordinateOverflow {
            cell: self.label.clone(),
        }
    }

    /// An encoder for a part of tile `k`, measuring coverage over the tile's loose bounds.
    fn encoder(&self, k: Key) -> TileEncoder {
        TileEncoder::with_coverage(loose_tile_bounds(
            self.root,
            self.log2_side,
            TileKey {
                level: k.0,
                ty: k.1,
                tx: k.2,
            },
        ))
    }

    fn held(&self) -> u64 {
        self.buf.len() as u64 + self.index.len() as u64 * ENTRY_COST
    }

    /// Queues a record for its tile; `put` writes it. Memory held, with what a spill then adds
    /// (`RUN_PIPE_BYTES`), stays within the share (a single record larger than the share is held
    /// alone).
    fn add(&mut self, bbox: &Rect, put: impl FnOnce(&mut Vec<u8>)) -> Result<()> {
        self.tick()?;
        let key = tile_level_for(self.root, self.log2_side, self.leaf_level, bbox);
        self.scratch.clear();
        put(&mut self.scratch);
        if !self.index.is_empty()
            && self.held() + self.scratch.len() as u64 + ENTRY_COST + RUN_PIPE_BYTES > self.share
        {
            self.spill()?;
        }
        self.index.push((
            (key.level, key.ty, key.tx),
            self.buf.len(),
            self.scratch.len(),
        ));
        self.buf.extend_from_slice(&self.scratch);
        self.peak = self.peak.max(self.held());
        Ok(())
    }

    fn shape(&mut self, s: &Shape) -> Result<()> {
        // A long explicit repetition is queued as consecutive records, each with a slice of the
        // offsets: the same placements, and none too big to decode within a block.
        if let Some(Rep::Explicit(offsets)) = &s.rep
            && offsets.len() > MAX_REP_OFFSETS
        {
            for chunk in offsets.chunks(MAX_REP_OFFSETS) {
                let piece = Shape {
                    key: s.key,
                    geometry: s.geometry.clone(),
                    rep: Some(Rep::Explicit(chunk.to_vec())),
                    properties: s.properties,
                };
                self.shape_piece(&piece)?;
            }
            return Ok(());
        }
        self.shape_piece(s)
    }

    fn shape_piece(&mut self, s: &Shape) -> Result<()> {
        let bbox = rep_bbox(&s.geometry.bbox(), s.rep.as_ref()).ok_or_else(|| self.overflow())?;
        self.add(&bbox, |out| put_shape_record(out, s))
    }

    fn text(&mut self, t: TextRaw) -> Result<()> {
        if let Some(Rep::Explicit(offsets)) = &t.rep
            && offsets.len() > MAX_REP_OFFSETS
        {
            for chunk in offsets.chunks(MAX_REP_OFFSETS) {
                let piece = TextRaw {
                    key: t.key,
                    string: t.string.clone(),
                    at: t.at,
                    rep: Some(Rep::Explicit(chunk.to_vec())),
                    properties: t.properties,
                };
                self.text_piece(piece)?;
            }
            return Ok(());
        }
        self.text_piece(t)
    }

    fn text_piece(&mut self, t: TextRaw) -> Result<()> {
        let id = self.ids.id(&t.string)?;
        let at = Rect {
            min: t.at,
            max: t.at,
        };
        let bbox = rep_bbox(&at, t.rep.as_ref()).ok_or_else(|| self.overflow())?;
        self.add(&bbox, |out| put_text_record(out, &t, id))
    }

    fn run_writer(&mut self) -> Result<RunWriter> {
        let mut p = self.run_base.clone().into_os_string();
        p.push(format!(".r{}", self.run_seq));
        self.run_seq += 1;
        RunWriter::create(p.into(), self.meter.clone(), self.cancel.clone())
    }

    /// Writes the queued records, sorted by tile (records of one tile keep their order), as a
    /// new run.
    fn spill(&mut self) -> Result<()> {
        check_cancel(self.cancel.as_ref())?;
        self.index.sort_by_key(|e| e.0);
        // The records stay held while the run's pieces are in flight.
        self.peak = self.peak.max(self.held() + RUN_PIPE_BYTES);
        let mut out = self.run_writer()?;
        for &(key, start, len) in &self.index {
            out.put(key, &self.buf[start..start + len])?;
        }
        let run = out.finish()?;
        self.runs.push(run);
        self.buf.clear();
        self.index.clear();
        Ok(())
    }

    /// Compresses the encoder's records as the next part of tile `k`; with `ahead` set (while the
    /// runs are merged) a helper thread does that and the part is written when it is back, in the
    /// order the parts were emitted.
    fn emit(&mut self, k: Key, part: &mut u32, enc: TileEncoder) -> Result<()> {
        check_cancel(self.cancel.as_ref())?;
        if enc.is_empty() {
            return Ok(());
        }
        if enc.raw_len() > MAX_BLOCK_RAW {
            self.oversize = true;
            return Ok(());
        }
        if self.ahead.is_none() {
            let finished = enc.finish_all();
            self.complete(k, *part, finished)?;
        } else {
            while self.ahead.as_ref().is_some_and(|a| a.out >= FINISH_AHEAD) {
                self.take_finished()?;
            }
            let a = self.ahead.as_mut().expect("checked above");
            a.send(k, *part, enc)?;
        }
        *part += 1;
        Ok(())
    }

    /// Writes a finished part: its data, its coverage grids and its record.
    fn complete(&mut self, k: Key, part: u32, (t, coverage, fine): Finished) -> Result<()> {
        let offset = self.sink.append(&t.data)?;
        let (coverage_offset, coverage_len, coverage_crc32) = match &coverage {
            Some((blob, crc)) => (self.cov_sink.append(blob)?, blob.len() as u32, *crc),
            None => (0, 0, 0),
        };
        let (fine_offset, fine_len, fine_crc32) = match &fine {
            Some((blob, crc)) => (self.cov_sink.append(blob)?, blob.len() as u32, *crc),
            None => (0, 0, 0),
        };
        self.parts.push(PartMeta {
            key: k,
            part,
            offset,
            len: t.data.len() as u32,
            raw_len: t.raw_len,
            footprint: t.footprint,
            crc32: t.crc32,
            shapes: t.shape_count,
            texts: t.text_count,
            summaries: t.summaries,
            coverage_offset,
            coverage_len,
            coverage_crc32,
            fine_offset,
            fine_len,
            fine_crc32,
        });
        Ok(())
    }

    /// Writes the oldest part the helper has, waiting for it.
    fn take_finished(&mut self) -> Result<()> {
        let (k, part, finished) = self
            .ahead
            .as_mut()
            .expect("only called with a helper")
            .take()?;
        self.complete(k, part, finished)
    }

    /// Writes every part still with the helper, then stops it.
    fn drain(&mut self) -> Result<()> {
        while self.ahead.as_ref().is_some_and(|a| a.out > 0) {
            self.take_finished()?;
        }
        self.ahead = None;
        Ok(())
    }

    /// Adds one record to tile `k`'s encoder, closing a part whenever the raw stream reaches
    /// `part_raw` (a shape too big to share one gets a part of its own).
    fn encode(
        &mut self,
        k: Key,
        bytes: &[u8],
        enc: &mut TileEncoder,
        part: &mut u32,
    ) -> Result<()> {
        self.tick()?;
        if self.oversize {
            return Ok(());
        }
        let record = read_record(&mut ByteReader::new(bytes))?;
        let decoded = match &record {
            Record::Shape(s) => {
                let points = match &s.geometry {
                    Geometry::Polygon(p) => p.len(),
                    Geometry::Rect(_) => 0,
                };
                decoded_of(points, s.rep.as_ref())
            }
            Record::Text(t, id) => decoded_of(0, t.rep.as_ref()) + self.ids.len_of(*id) as u64,
        };
        if decoded > MAX_LONE_FOOTPRINT {
            self.oversize = true;
            return Ok(());
        }
        let est = match &record {
            Record::Shape(s) => shape_estimate(s),
            Record::Text(t, _) => 40 + rep_estimate(t.rep.as_ref()),
        };
        if est >= self.part_raw / 4 && enc.buffered() > 0 {
            let next = self.encoder(k);
            self.emit(k, part, std::mem::replace(enc, next))?;
        }
        let before = enc.buffered();
        match &record {
            Record::Shape(s) => enc.shape(s),
            Record::Text(t, id) => enc.text_sized(t, *id, self.ids.len_of(*id)),
        }
        // A record over `MAX_RECORD_FOOTPRINT` is alone in its part (it is big enough to close
        // the part before and after it) and is written as long as it is within
        // `MAX_LONE_FOOTPRINT`; over that, the cell is left untiled.
        if enc.buffered() - before + decoded > MAX_LONE_FOOTPRINT {
            self.oversize = true;
            return Ok(());
        }
        // A part with a big record is closed after it, so that the record is alone with whatever
        // came before it and a part is never a big record and a full part's worth besides.
        if est >= self.part_raw / 4 || enc.buffered() >= self.part_raw {
            let next = self.encoder(k);
            self.emit(k, part, std::mem::replace(enc, next))?;
        }
        Ok(())
    }

    fn finish(mut self) -> Result<TiledCell> {
        // Groups of records of one tile arrive together and in order, from memory or by merging.
        let mut cur: Option<(Key, TileEncoder, u32)> = None;
        if self.runs.is_empty() {
            self.index.sort_by_key(|e| e.0);
            let buf = std::mem::take(&mut self.buf);
            let index = std::mem::take(&mut self.index);
            for (key, start, len) in index {
                self.feed(&mut cur, key, &buf[start..start + len])?;
            }
        } else {
            self.spill()?;
            // The queue is spent: its memory goes to the merges, the pieces and the parts the
            // helper holds, which the build counts as parts in flight, not as queue.
            self.buf = Vec::new();
            self.index = Vec::new();
            // Merge consecutive runs until few enough remain, keeping their order. The groups
            // of a pass are independent, so a few go at once.
            let jobs = (self.share / MERGE_JOB_SHARE).clamp(1, MERGE_JOBS) as usize;
            let jobs = jobs.min(self.merge_jobs);
            while self.runs.len() > FAN_IN {
                let mut old = std::mem::take(&mut self.runs);
                let mut groups = Vec::new();
                while !old.is_empty() {
                    groups.push(old.drain(..FAN_IN.min(old.len())).collect::<Vec<Run>>());
                }
                let mut next = Vec::with_capacity(groups.len());
                let mut groups = groups.into_iter();
                loop {
                    let batch: Vec<Vec<Run>> = groups.by_ref().take(jobs).collect();
                    if batch.is_empty() {
                        break;
                    }
                    let outs = batch
                        .iter()
                        .map(|_| self.run_writer())
                        .collect::<Result<Vec<_>>>()?;
                    next.extend(merge_groups(batch, outs, self.cancel.as_ref())?);
                }
                self.runs = next;
            }
            let runs = std::mem::take(&mut self.runs);
            self.ahead = Some(Finisher::start(self.cancel.clone())?);
            let cancel = self.cancel.clone();
            merge_ahead(
                runs,
                &mut |k, body| self.feed(&mut cur, k, body),
                cancel.as_ref(),
            )?;
        }
        if let Some((k, enc, mut part)) = cur.take() {
            self.emit(k, &mut part, enc)?;
        }
        self.drain()?;
        self.parts.sort_by_key(|p| (p.key, p.part));
        Ok(TiledCell {
            root: self.root,
            log2_side: self.log2_side,
            leaf_level: self.leaf_level,
            parts: self.parts,
            data: self.sink.finish()?,
            cov: self.cov_sink.finish()?,
            oversize: self.oversize,
            peak_bytes: self.peak,
        })
    }

    /// Hands a record to the tile being built, closing the previous tile first if this record
    /// starts another.
    fn feed(
        &mut self,
        cur: &mut Option<(Key, TileEncoder, u32)>,
        key: Key,
        body: &[u8],
    ) -> Result<()> {
        if cur.as_ref().is_some_and(|c| c.0 != key)
            && let Some((k, enc, mut part)) = cur.take()
        {
            self.emit(k, &mut part, enc)?;
        }
        if cur.is_none() {
            *cur = Some((key, self.encoder(key), 0));
        }
        let (k, enc, part) = cur.as_mut().expect("set above");
        self.encode(*k, body, enc, part)
    }
}

/// The parts of the options and budget that shape tiles.
#[derive(Clone, Copy)]
pub(super) struct TileParams {
    pub leaf_target_shapes: u64,
    pub leaf_target_raw_bytes: u64,
    pub max_tile_levels: u8,
    /// Bytes of tile buffers one cell may hold.
    pub share: u64,
    /// Raw bytes after which a tile's stream is closed as a part.
    pub part_raw: u64,
    /// Most groups of runs one cell merges at once: the workers not taken by other cells.
    pub merge_jobs: usize,
}

fn tile_file(work: &Path, id: usize) -> PathBuf {
    work.join(format!("tile.{id}"))
}

/// Tiles cell `id` by reading it back from the source.
pub(super) fn tile_cell(
    ctx: &Ctx,
    ids: &TextIds,
    params: &TileParams,
    id: usize,
    name: &str,
    cell: &CellScan,
) -> Result<TiledCell> {
    let mut tiler = Tiler::new(
        cell,
        name.to_string(),
        ids,
        params,
        tile_file(ctx.work, id),
        ctx.meter.clone(),
        ctx.opts.cancel.clone(),
    );
    // A cell of few shapes and very many instances is read through without a record to tile, so
    // the instances are counted for the flag too.
    let mut skipped = 0u32;
    ctx.src
        .read_cell(name, cell.range.clone(), &mut |ev| match ev {
            SourceEvent::Shape(s) => tiler.shape(&s),
            SourceEvent::Text(t) => tiler.text(t),
            _ => {
                skipped += 1;
                if skipped.is_multiple_of(65_536) {
                    check_cancel(ctx.opts.cancel.as_ref())?;
                }
                Ok(())
            }
        })?;
    ctx.mapped
        .release(cell.range.start as usize..cell.range.end as usize);
    tiler.finish()
}

/// Tiles every cell of a source that cannot be read cell by cell, in one more sequential scan.
/// Cells arrive in the order of the first scan, so the `n`th cell started is `cells[n]`.
pub(super) fn tile_by_scan(
    ctx: &Ctx,
    ids: &TextIds,
    params: &TileParams,
    cells: &[(String, &CellScan)],
) -> Result<Vec<TiledCell>> {
    let mut out: Vec<TiledCell> = Vec::with_capacity(cells.len());
    let mut current: Option<Tiler> = None;
    let mut next = 0usize;
    let mut skipped = 0u32;
    ctx.src.scan(&mut |ev| match ev {
        SourceEvent::CellStart { .. } => {
            check_cancel(ctx.opts.cancel.as_ref())?;
            let (n, scan) = cells.get(next).ok_or(IndexError::Corrupt {
                what: "the source changed between scans",
                offset: 0,
            })?;
            current = Some(Tiler::new(
                scan,
                n.clone(),
                ids,
                params,
                tile_file(ctx.work, next),
                ctx.meter.clone(),
                ctx.opts.cancel.clone(),
            ));
            next += 1;
            Ok(())
        }
        SourceEvent::CellEnd { .. } => {
            if let Some(t) = current.take() {
                out.push(t.finish()?);
            }
            Ok(())
        }
        SourceEvent::Shape(s) => current.as_mut().map_or(Ok(()), |t| t.shape(&s)),
        SourceEvent::Text(t) => current.as_mut().map_or(Ok(()), |c| c.text(t)),
        SourceEvent::Instance(_) => {
            skipped += 1;
            if skipped.is_multiple_of(65_536) {
                check_cancel(ctx.opts.cancel.as_ref())?;
            }
            Ok(())
        }
        SourceEvent::Properties { .. } => Ok(()),
    })?;
    if out.len() != cells.len() {
        return Err(IndexError::Corrupt {
            what: "the source changed between scans",
            offset: 0,
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Records ascending by key, each with a body of a different length.
    fn records(n: u32, salt: u32) -> Vec<(Key, Vec<u8>)> {
        let mut recs: Vec<(Key, Vec<u8>)> = (0..n)
            .map(|i| {
                let key = (0u8, i / 7, i % 3);
                let len = ((i.wrapping_mul(2_654_435_761) ^ salt) % 300) as usize;
                (key, vec![(i ^ salt) as u8; len])
            })
            .collect();
        // A run is sorted by key, and records of one key keep their order.
        recs.sort_by_key(|r| r.0);
        recs
    }

    fn write_run(dir: &Path, name: &str, recs: &[(Key, Vec<u8>)], meter: &Arc<DiskMeter>) -> Run {
        let mut w = RunWriter::create(dir.join(name), meter.clone(), None).unwrap();
        for (k, body) in recs {
            w.put(*k, body).unwrap();
        }
        w.finish().unwrap()
    }

    #[test]
    fn a_run_written_through_the_helper_merges_back_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let meter = Arc::new(DiskMeter::default());
        // Enough records for many pieces, so the bounded channel fills and drains.
        let (a, b) = (records(60_000, 1), records(40_000, 2));
        let runs = vec![
            write_run(dir.path(), "a", &a, &meter),
            write_run(dir.path(), "b", &b, &meter),
        ];
        let mut got = Vec::new();
        merge_ahead(
            runs,
            &mut |k, body| {
                got.push((k, body.to_vec()));
                Ok(())
            },
            None,
        )
        .unwrap();
        // Ascending by key; equal keys with the first run's records first.
        let mut want: Vec<(Key, Vec<u8>)> = a.into_iter().chain(b).collect();
        want.sort_by_key(|r| r.0);
        assert_eq!(got.len(), want.len());
        assert!(
            got == want,
            "the merged records differ from the sorted input"
        );
        assert_eq!(meter_now(&meter), 0, "the runs' segments were all deleted");
    }

    fn meter_now(m: &DiskMeter) -> u64 {
        m.restart_peak()
    }

    #[test]
    fn groups_merged_at_once_come_back_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let meter = Arc::new(DiskMeter::default());
        let mut want: Vec<(Key, Vec<u8>)> = Vec::new();
        let mut groups = Vec::new();
        for g in 0..3u32 {
            let (a, b) = (records(5_000 + g, 10 + g), records(4_000, 20 + g));
            groups.push(vec![
                write_run(dir.path(), &format!("g{g}a"), &a, &meter),
                write_run(dir.path(), &format!("g{g}b"), &b, &meter),
            ]);
            // Each merged run holds its group's records, ascending, the group's first run first.
            let mut recs: Vec<_> = a.into_iter().chain(b).collect();
            recs.sort_by_key(|r| r.0);
            want.extend(recs);
        }
        let outs = (0..3)
            .map(|g| RunWriter::create(dir.path().join(format!("m{g}")), meter.clone(), None))
            .collect::<Result<Vec<_>>>()
            .unwrap();
        let merged = merge_groups(groups, outs, None).unwrap();
        assert_eq!(merged.len(), 3);
        // Reading the three back one after another gives the groups in order.
        let mut got = Vec::new();
        for run in merged {
            merge(
                vec![run],
                &mut |k, body| {
                    got.push((k, body.to_vec()));
                    Ok(())
                },
                None,
            )
            .unwrap();
        }
        assert!(
            got == want,
            "the merged runs differ from the groups in order"
        );
    }

    #[test]
    fn a_consumer_that_fails_stops_the_merge_without_hanging() {
        let dir = tempfile::tempdir().unwrap();
        let meter = Arc::new(DiskMeter::default());
        let runs = vec![write_run(dir.path(), "a", &records(200_000, 3), &meter)];
        let mut seen = 0u32;
        let err = merge_ahead(
            runs,
            &mut |_, _| {
                seen += 1;
                if seen == 1000 {
                    Err(IndexError::Unsupported("stop here".to_string()))
                } else {
                    Ok(())
                }
            },
            None,
        )
        .unwrap_err();
        assert!(err.to_string().contains("stop here"), "{err}");
        assert_eq!(seen, 1000);
    }

    /// Runs `f` on a thread and fails if it has not finished in 60 seconds, so that a drop that
    /// waits for ever is a failure and not a hung test run. A hung thread is left behind.
    fn finishes_in_time(f: impl FnOnce() + Send + 'static) {
        let (done, wait) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            f();
            let _ = done.send(());
        });
        assert!(
            wait.recv_timeout(std::time::Duration::from_secs(60))
                .is_ok(),
            "did not finish in 60 seconds"
        );
    }

    #[test]
    fn a_run_dropped_unfinished_does_not_hang() {
        finishes_in_time(|| {
            let dir = tempfile::tempdir().unwrap();
            let meter = Arc::new(DiskMeter::default());
            let mut w = RunWriter::create(dir.path().join("x"), meter, None).unwrap();
            for (k, body) in records(50_000, 4) {
                w.put(k, &body).unwrap();
            }
            // Drop joins the compressor, which finishes its stream and exits.
            drop(w);
        });
    }

    #[test]
    fn a_run_compressor_that_cannot_write_reports_it() {
        let dir = tempfile::tempdir().unwrap();
        let meter = Arc::new(DiskMeter::default());
        // Its segments cannot be created: the directory is not there.
        let base = dir.path().join("missing").join("run");
        let mut w = RunWriter::create(base, meter, None).unwrap();
        let mut failed = false;
        for (k, body) in records(100_000, 5) {
            if w.put(k, &body).is_err() {
                failed = true;
                break;
            }
        }
        assert!(failed || w.finish().is_err(), "the write error was lost");
    }

    #[test]
    fn a_finisher_dropped_with_parts_out_joins_its_thread() {
        finishes_in_time(|| {
            let mut f = Finisher::start(None).unwrap();
            f.send((0, 0, 0), 0, TileEncoder::new()).unwrap();
            f.send((0, 0, 1), 0, TileEncoder::new()).unwrap();
            assert_eq!(f.out, 2);
            drop(f);
        });
    }

    #[test]
    fn a_finisher_returns_parts_in_the_order_sent() {
        let mut f = Finisher::start(None).unwrap();
        f.send((0, 0, 0), 0, TileEncoder::new()).unwrap();
        f.send((0, 0, 1), 1, TileEncoder::new()).unwrap();
        assert_eq!(f.take().unwrap().1, 0);
        assert_eq!(f.take().unwrap().1, 1);
        assert_eq!(f.out, 0);
    }
}
