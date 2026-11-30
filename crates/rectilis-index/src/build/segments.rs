// SPDX-License-Identifier: MIT OR Apache-2.0
//! Work files kept as a row of segments of at most `SEGMENT` bytes, so that a reader which has
//! finished with a segment can delete it. A sequential reader of a sorted run, or the build
//! reading a cell's tile output once, front to back, then frees the disk as it goes instead of
//! holding the whole file until the end.
use std::fs::{self, File};
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use crate::disk::DiskMeter;

/// Bytes in a full segment.
pub(super) const SEGMENT: u64 = 1 << 20;
/// A file written with `ramp` starts with this many segments of `RAMP_SEGMENT` bytes, so that a
/// short file (a run of a few hundred KiB) can still be freed in steps.
const RAMP_SEGMENTS: usize = 4;
const RAMP_SEGMENT: u64 = 128 << 10;

fn segment_path(base: &Path, i: u32) -> PathBuf {
    let mut p = base.as_os_str().to_owned();
    p.push(format!(".s{i}"));
    p.into()
}

/// The segments of one finished file. Dropping it deletes the ones still there.
pub(super) struct SegSet {
    base: PathBuf,
    /// The size of each segment.
    lens: Vec<u64>,
    /// Segments below this one are deleted.
    live_from: AtomicU32,
    meter: Arc<DiskMeter>,
}

impl SegSet {
    fn count(&self) -> u32 {
        self.lens.len() as u32
    }

    fn total(&self) -> u64 {
        self.lens.iter().sum()
    }

    /// Deletes the segments below `upto` that are still there.
    fn remove_below(&self, upto: u32) {
        let upto = upto.min(self.count());
        let from = self.live_from.fetch_max(upto, Ordering::Relaxed);
        for i in from..upto {
            if fs::remove_file(segment_path(&self.base, i)).is_ok() {
                self.meter.sub(self.lens[i as usize]);
            }
        }
    }
}

impl Drop for SegSet {
    fn drop(&mut self) {
        self.remove_below(self.count());
    }
}

/// Writes a file as a row of segments.
pub(super) struct SegWriter {
    base: PathBuf,
    meter: Arc<DiskMeter>,
    cur: Option<BufWriter<File>>,
    in_cur: u64,
    lens: Vec<u64>,
    ramp: bool,
}

impl SegWriter {
    /// A writer of segments `<base>.s<n>`: all of `SEGMENT` bytes, or with `ramp` the first few
    /// smaller.
    pub fn new(base: PathBuf, meter: Arc<DiskMeter>, ramp: bool) -> SegWriter {
        SegWriter {
            base,
            meter,
            cur: None,
            in_cur: 0,
            lens: Vec::new(),
            ramp,
        }
    }

    /// The size the segment being written is closed at.
    fn cap(&self) -> u64 {
        if self.ramp && self.lens.len() < RAMP_SEGMENTS {
            RAMP_SEGMENT
        } else {
            SEGMENT
        }
    }

    fn close_segment(&mut self) -> io::Result<()> {
        if let Some(mut f) = self.cur.take() {
            f.flush()?;
            self.lens.push(self.in_cur);
        }
        Ok(())
    }

    pub fn finish(mut self) -> io::Result<SegSet> {
        self.close_segment()?;
        Ok(SegSet {
            base: self.base,
            lens: self.lens,
            live_from: AtomicU32::new(0),
            meter: self.meter,
        })
    }
}

impl Write for SegWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if self.cur.is_some() && self.in_cur >= self.cap() {
            self.close_segment()?;
        }
        if self.cur.is_none() {
            let path = segment_path(&self.base, self.lens.len() as u32);
            self.cur = Some(BufWriter::with_capacity(1 << 16, File::create(path)?));
            self.in_cur = 0;
        }
        let n = buf.len().min((self.cap() - self.in_cur) as usize);
        let out = self.cur.as_mut().expect("opened above");
        out.write_all(&buf[..n])?;
        self.in_cur += n as u64;
        self.meter.add(n as u64);
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        match &mut self.cur {
            Some(f) => f.flush(),
            None => Ok(()),
        }
    }
}

/// Reads a file front to back, deleting each segment once it has been read to the end.
pub(super) struct SegReader {
    set: SegSet,
    cur: Option<File>,
    next: u32,
}

impl SegReader {
    pub fn new(set: SegSet) -> SegReader {
        SegReader {
            set,
            cur: None,
            next: 0,
        }
    }
}

impl Read for SegReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            if self.cur.is_none() {
                if self.next >= self.set.count() {
                    return Ok(0);
                }
                self.cur = Some(File::open(segment_path(&self.set.base, self.next))?);
                self.next += 1;
            }
            let n = self.cur.as_mut().expect("opened above").read(buf)?;
            if n > 0 || buf.is_empty() {
                return Ok(n);
            }
            self.cur = None;
            self.set.remove_below(self.next);
        }
    }
}

/// Reads ranges of a finished file in ascending order of offset, deleting the segments before
/// the one a range starts in.
pub(super) struct SegCursor<'a> {
    set: &'a SegSet,
    open: Option<(u32, File)>,
}

impl<'a> SegCursor<'a> {
    pub fn new(set: &'a SegSet) -> SegCursor<'a> {
        SegCursor { set, open: None }
    }

    pub fn read(&mut self, offset: u64, len: u32) -> io::Result<Vec<u8>> {
        let end = offset + u64::from(len);
        if end > self.set.total() {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "a tile work file was cut short",
            ));
        }
        let first = (offset / SEGMENT) as u32;
        if first < self.set.live_from.load(Ordering::Relaxed) {
            return Err(io::Error::other("a tile work file was read out of order"));
        }
        if self.open.as_ref().is_some_and(|(i, _)| *i < first) {
            self.open = None;
        }
        self.set.remove_below(first);
        let mut out = vec![0u8; len as usize];
        let mut done = 0usize;
        while done < out.len() {
            let at = offset + done as u64;
            let i = (at / SEGMENT) as u32;
            if self.open.as_ref().is_none_or(|(j, _)| *j != i) {
                self.open = Some((i, File::open(segment_path(&self.set.base, i))?));
            }
            let (_, f) = self.open.as_mut().expect("opened above");
            f.seek(SeekFrom::Start(at % SEGMENT))?;
            let room = (SEGMENT - at % SEGMENT) as usize;
            let n = room.min(out.len() - done);
            f.read_exact(&mut out[done..done + n])?;
            done += n;
        }
        Ok(out)
    }
}
