// SPDX-License-Identifier: MIT OR Apache-2.0
//! Instance spill files: while cells are scanned, their instances go to disk in a compact
//! record form, so the scan holds no cell's instance list and the later passes (hierarchy and
//! instance blocks) can read one cell's instances back by byte range.
//!
//! The records are cut into blocks of at least `BLOCK` bytes, each DEFLATEd on its own, and a table
//! of where every block starts (in the record stream and in the file) makes a byte range of the
//! stream addressable: a reader inflates just the blocks the range touches. Offsets everywhere
//! else are positions in the record stream, not in the file. The blocks are kept in segment files
//! of about `SEGMENT` bytes, whole blocks to a segment, so that the cells of a chunk, written in
//! order, can delete what they have read.
//!
//! A record is the child's chunk-local id as a varint, a flags byte (bit 0 mirror, bit 1 an angle
//! follows as an `f64`, bit 2 a magnification follows, bit 3 a grid repetition, bit 4 an explicit
//! one, bit 5 a `PropertyRef` follows last), the position as two zigzag varints, then the optional
//! values and the repetition body as in tiles.
use std::fs::File;
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use flate2::Compression;
use flate2::read::DeflateDecoder;
use rectilis_geom::Point;

use crate::disk::DiskMeter;
use crate::error::IndexError;
use crate::model::{CancelFlag, Placement, PropertyRef, Rep};
use crate::tiles::{put_rep_body, read_rep_body};
use crate::varint::{ByteReader, put_svarint, put_uvarint};

const MIRROR: u8 = 1;
const ANGLE: u8 = 1 << 1;
const MAG: u8 = 1 << 2;
const GRID: u8 = 1 << 3;
const EXPLICIT: u8 = 1 << 4;
const PROPS: u8 = 1 << 5;

/// Records are gathered to about this many bytes before a block is compressed.
const BLOCK: usize = 128 << 10;
/// A segment is closed once it holds this many bytes.
const SEGMENT: u64 = 1 << 20;

struct BlockRef {
    /// Offset in the record stream of the block's first record.
    stream: u64,
    seg: u32,
    /// Offset and length in the segment file.
    at: u64,
    len: u32,
}

/// Numbers the spill files of the process, so that a reader can tell whose block it holds.
static NEXT_ID: AtomicU64 = AtomicU64::new(0);

/// How many blocks have been read from disk and inflated, in all.
static INFLATIONS: AtomicU64 = AtomicU64::new(0);

pub(super) fn inflations() -> u64 {
    INFLATIONS.load(Ordering::Relaxed)
}

/// Where the blocks of one spill file are.
pub(super) struct SpillBlocks {
    id: u64,
    base: PathBuf,
    blocks: Vec<BlockRef>,
    /// The size of each segment file.
    seg_len: Vec<u64>,
    stream_end: u64,
    /// Segments below this one are deleted.
    freed: usize,
}

fn segment(base: &Path, seg: usize) -> PathBuf {
    let mut p = base.as_os_str().to_owned();
    p.push(format!(".s{seg}"));
    p.into()
}

impl SpillBlocks {
    /// Deletes the segments before the block that holds `stream_offset`: what lies before it
    /// has been read for the last time.
    pub fn free_before(&mut self, stream_offset: u64, reader: &mut SpillReader, meter: &DiskMeter) {
        let i = self
            .blocks
            .partition_point(|b| b.stream <= stream_offset)
            .saturating_sub(1);
        if let Some(b) = self.blocks.get(i) {
            self.free_to(b.seg as usize, reader, meter);
        }
    }

    /// Deletes every segment still there.
    pub fn free_all(&mut self, reader: &mut SpillReader, meter: &DiskMeter) {
        self.free_to(self.seg_len.len(), reader, meter);
    }

    fn free_to(&mut self, seg: usize, reader: &mut SpillReader, meter: &DiskMeter) {
        // A segment cannot be deleted while a handle on it is open on every platform.
        reader.close_below(self.id, seg);
        while self.freed < seg.min(self.seg_len.len()) {
            if std::fs::remove_file(segment(&self.base, self.freed)).is_ok() {
                meter.sub(self.seg_len[self.freed]);
            }
            self.freed += 1;
        }
    }
}

pub(super) struct SpillWriter {
    cur: Option<BufWriter<File>>,
    cur_len: u64,
    /// The length of the record stream so far.
    pos: u64,
    /// The record being built.
    buf: Vec<u8>,
    /// The records of the block being gathered.
    block: Vec<u8>,
    blocks: SpillBlocks,
    meter: Arc<DiskMeter>,
    /// Looked at before every block is written.
    cancel: Option<CancelFlag>,
}

impl SpillWriter {
    /// A writer whose segments are `<base>.s<n>`. Once `cancel` is set, the next block fails
    /// with the error that `IndexError::from` reads as `Cancelled`.
    pub fn create(
        base: &Path,
        meter: Arc<DiskMeter>,
        cancel: Option<CancelFlag>,
    ) -> io::Result<SpillWriter> {
        Ok(SpillWriter {
            cur: None,
            cur_len: 0,
            pos: 0,
            buf: Vec::new(),
            block: Vec::new(),
            blocks: SpillBlocks {
                id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
                base: base.to_owned(),
                blocks: Vec::new(),
                seg_len: Vec::new(),
                stream_end: 0,
                freed: 0,
            },
            meter,
            cancel,
        })
    }

    /// The offset in the record stream the next record will be written at.
    pub fn pos(&self) -> u64 {
        self.pos
    }

    pub fn instance(
        &mut self,
        child: u32,
        p: &Placement,
        rep: Option<&Rep>,
        properties: Option<PropertyRef>,
    ) -> io::Result<()> {
        self.buf.clear();
        put_uvarint(&mut self.buf, u64::from(child));
        let mut flags = u8::from(p.mirror_x) * MIRROR;
        if p.angle_deg.to_bits() != 0f64.to_bits() {
            flags |= ANGLE;
        }
        if p.magnification.to_bits() != 1f64.to_bits() {
            flags |= MAG;
        }
        flags |= match rep {
            None => 0,
            Some(Rep::Grid { .. }) => GRID,
            Some(Rep::Explicit(_)) => EXPLICIT,
        };
        if properties.is_some() {
            flags |= PROPS;
        }
        self.buf.push(flags);
        put_svarint(&mut self.buf, p.at.x);
        put_svarint(&mut self.buf, p.at.y);
        if flags & ANGLE != 0 {
            self.buf.extend_from_slice(&p.angle_deg.to_le_bytes());
        }
        if flags & MAG != 0 {
            self.buf.extend_from_slice(&p.magnification.to_le_bytes());
        }
        if let Some(rep) = rep {
            put_rep_body(&mut self.buf, rep);
        }
        if let Some(r) = properties {
            put_uvarint(&mut self.buf, u64::from(r.0));
        }
        self.block.extend_from_slice(&self.buf);
        self.pos += self.buf.len() as u64;
        if self.buf.capacity() > 1 << 20 {
            self.buf = Vec::new();
        }
        if self.block.len() >= BLOCK {
            self.close_block()?;
        }
        Ok(())
    }

    /// Compresses the gathered records as the next block.
    fn close_block(&mut self) -> io::Result<()> {
        if self.block.is_empty() {
            return Ok(());
        }
        if self.cancel.as_ref().is_some_and(CancelFlag::is_cancelled) {
            return Err(crate::error::cancelled_io());
        }
        let stream = self.pos - self.block.len() as u64;
        let packed = crate::blocks::deflate(Compression::fast().level(), &self.block);
        let len = u32::try_from(packed.len())
            .map_err(|_| io::Error::other("a spill block is over 4 GiB"))?;
        if self.cur.is_some() && self.cur_len >= SEGMENT {
            self.close_segment()?;
        }
        if self.cur.is_none() {
            let path = segment(&self.blocks.base, self.blocks.seg_len.len());
            self.cur = Some(BufWriter::new(File::create(path)?));
            self.cur_len = 0;
        }
        let out = self.cur.as_mut().expect("opened above");
        out.write_all(&packed)?;
        self.blocks.blocks.push(BlockRef {
            stream,
            seg: self.blocks.seg_len.len() as u32,
            at: self.cur_len,
            len,
        });
        self.cur_len += packed.len() as u64;
        self.meter.add(packed.len() as u64);
        self.block.clear();
        if self.block.capacity() > 4 * BLOCK {
            self.block = Vec::new();
        }
        Ok(())
    }

    fn close_segment(&mut self) -> io::Result<()> {
        if let Some(mut out) = self.cur.take() {
            out.flush()?;
            self.blocks.seg_len.push(self.cur_len);
        }
        Ok(())
    }

    pub fn finish(mut self) -> io::Result<SpillBlocks> {
        self.close_block()?;
        self.close_segment()?;
        self.blocks.stream_end = self.pos;
        Ok(self.blocks)
    }
}

pub(super) struct SpilledInstance {
    /// Local to the spill file's chunk.
    pub child: u32,
    pub placement: Placement,
    pub rep: Option<Rep>,
    pub properties: Option<PropertyRef>,
}

/// The segment file and the inflated block the last read left behind. The cells of a phase are
/// read in an order close to the order they were written in, so most reads find the block, or at
/// least the file, already open, instead of opening a file and inflating a whole block for the
/// few dozen bytes of one small cell.
///
/// It holds one packed and one inflated block, each about `BLOCK` bytes (more only when one
/// record is bigger, and a cell's records are charged by the scan as it is read).
#[derive(Default)]
pub(super) struct SpillReader {
    /// `(spill id, segment)` and the open file.
    file: Option<((u64, u32), File)>,
    /// `(spill id, block index)` of what `raw` holds.
    held: Option<(u64, usize)>,
    packed: Vec<u8>,
    raw: Vec<u8>,
}

impl SpillReader {
    /// Closes the open file if it is a segment of spill `id` below `seg`.
    fn close_below(&mut self, id: u64, seg: usize) {
        if matches!(&self.file, Some(((i, s), _)) if *i == id && (*s as usize) < seg) {
            self.file = None;
        }
    }

    /// The inflated block `i` of `blocks`, `len` bytes of record stream.
    fn block(&mut self, blocks: &SpillBlocks, i: usize, len: u64) -> Result<&[u8], IndexError> {
        let cut_short =
            || IndexError::Unsupported("an instance spill file was cut short".to_string());
        if self.held != Some((blocks.id, i)) {
            self.held = None;
            let b = &blocks.blocks[i];
            if (b.seg as usize) < blocks.freed {
                return Err(cut_short());
            }
            if self
                .file
                .as_ref()
                .is_none_or(|(k, _)| *k != (blocks.id, b.seg))
            {
                let file = File::open(segment(&blocks.base, b.seg as usize))?;
                self.file = Some(((blocks.id, b.seg), file));
            }
            let (_, file) = self.file.as_mut().expect("opened above");
            self.packed.resize(b.len as usize, 0);
            file.seek(SeekFrom::Start(b.at))?;
            file.read_exact(&mut self.packed)?;
            INFLATIONS.fetch_add(1, Ordering::Relaxed);
            self.raw.clear();
            DeflateDecoder::new(&self.packed[..]).read_to_end(&mut self.raw)?;
            if self.raw.len() as u64 != len {
                return Err(cut_short());
            }
            self.held = Some((blocks.id, i));
            if self.packed.capacity() > 4 * BLOCK {
                self.packed = Vec::new();
            }
            if self.raw.capacity() > 4 * BLOCK {
                // Keep the bytes, which are read next, and drop the spare room.
                self.raw.shrink_to_fit();
            }
        }
        Ok(&self.raw)
    }
}

/// Reads the instances stored in `range` of the record stream, handing each to `f`. Returns how
/// many there were. `range` starts and ends between records.
pub(super) fn for_each_instance(
    reader: &mut SpillReader,
    blocks: &SpillBlocks,
    range: Range<u64>,
    f: &mut dyn FnMut(SpilledInstance) -> Result<(), IndexError>,
) -> Result<u64, IndexError> {
    let cut_short = || IndexError::Unsupported("an instance spill file was cut short".to_string());
    if range.end > blocks.stream_end || range.start > range.end {
        return Err(cut_short());
    }
    let mut n = 0u64;
    if range.is_empty() {
        return Ok(n);
    }
    let first = blocks
        .blocks
        .partition_point(|b| b.stream <= range.start)
        .saturating_sub(1);
    for i in first..blocks.blocks.len() {
        let stream = blocks.blocks[i].stream;
        if stream >= range.end {
            break;
        }
        let next = blocks
            .blocks
            .get(i + 1)
            .map_or(blocks.stream_end, |n| n.stream);
        let raw = reader.block(blocks, i, next - stream)?;
        let lo = range.start.max(stream) - stream;
        let hi = range.end.min(next) - stream;
        n += read_records(&raw[lo as usize..hi as usize], f)?;
    }
    Ok(n)
}

fn read_records(
    bytes: &[u8],
    f: &mut dyn FnMut(SpilledInstance) -> Result<(), IndexError>,
) -> Result<u64, IndexError> {
    let mut r = ByteReader::new(bytes);
    let mut n = 0u64;
    // The build wrote these bytes itself, so no budget is kept.
    let mut unbounded = u64::MAX;
    while r.remaining() > 0 {
        let child = u32::try_from(r.uvarint()?).map_err(|_| r.corrupt("spilled child id"))?;
        let flags = r.u8()?;
        let at = Point::new(r.svarint()?, r.svarint()?);
        let angle_deg = if flags & ANGLE != 0 { r.f64()? } else { 0.0 };
        let magnification = if flags & MAG != 0 { r.f64()? } else { 1.0 };
        let rep = if flags & GRID != 0 {
            Some(read_rep_body(&mut r, false, &mut unbounded)?)
        } else if flags & EXPLICIT != 0 {
            Some(read_rep_body(&mut r, true, &mut unbounded)?)
        } else {
            None
        };
        let properties = if flags & PROPS != 0 {
            Some(crate::tiles::read_property_ref(&mut r)?)
        } else {
            None
        };
        f(SpilledInstance {
            child,
            placement: Placement {
                at,
                mirror_x: flags & MIRROR != 0,
                angle_deg,
                magnification,
            },
            rep,
            properties,
        })?;
        n += 1;
    }
    Ok(n)
}
