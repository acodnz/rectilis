// SPDX-License-Identifier: MIT OR Apache-2.0
//! Compressed block framing shared by tiles and instance blocks.
use std::cell::RefCell;
use std::io::Read;

use flate2::read::DeflateDecoder;
use flate2::{Compress, Compression, FlushCompress, Status};

use crate::error::IndexError;

/// Encoders close a tile part or an instance block rather than grow it past about this many raw
/// bytes, whatever the build's memory budget.
pub const BLOCK_SPLIT_RAW: u64 = 8 << 20;
/// The most memory one instance block may decode to (its instances and the offsets of their
/// repetitions, 16 bytes each), and one tile record's decoded points and offsets.
pub const MAX_RECORD_DECODED: u64 = 16 << 20;
/// The most a tile record may take in all, its raw bytes plus what it decodes to, when it is the
/// only record of its part.
pub const MAX_RECORD_FOOTPRINT: u64 = 24 << 20;
/// The most a tile record that is alone in its part may take in all, raw bytes plus decoded
/// size (its raw bytes are within `MAX_BLOCK_RAW`, which is about 1.6M vertices of the worst
/// kind, 16M of the best). A reader decodes such a part within `QueryOptions::lone_bytes`, which
/// the CLI takes from the part's recorded footprint; a record over this leaves its cell untiled.
pub const MAX_LONE_FOOTPRINT: u64 = 288 << 20;
/// The most offsets of an explicit repetition one record carries (4 MiB decoded). A longer one is
/// written as consecutive records, each with a slice of the offsets and everything else the
/// same, so the placements are the same.
pub const MAX_REP_OFFSETS: usize = 1 << 18;
/// The most raw bytes a block may declare: what the writer can emit, with margin.
///
/// A tile part closes once its encoder holds `part_raw` bytes, and `part_raw` is at most
/// `BLOCK_SPLIT_RAW`; a record of a quarter of that or more closes the part before it and, once
/// written, after it. So a part ends under `1.25 * BLOCK_SPLIT_RAW` (10 MiB), or holds one record
/// alone. Such a record's raw bytes and decoded size are within `MAX_LONE_FOOTPRINT`, and its
/// raw bytes within this limit. An instance block closes under `BLOCK_SPLIT_RAW`, and a chunked
/// instance is at most about 5 MiB. Four times `BLOCK_SPLIT_RAW` covers all of that with margin,
/// and the writer refuses anything over it (a cell whose part would pass it is left untiled,
/// see `IndexReport::untiled_oversize_cells`; an instance that would is `BudgetExceeded`), so it
/// never emits a block the reader refuses. The leaf target (`leaf_target_raw_bytes`) only chooses
/// how many tiles a cell is cut into, not how big a part may get.
///
/// The limit is not a ratio bound: DEFLATE tops out near 1,032 to 1 and a regular layout
/// compresses by hundreds, so a ratio low enough to matter would refuse blocks the writer emits.
/// What a hostile block can cost is bounded by the budget a decode is given instead (see
/// [`DEFAULT_DECODE_BYTES`] and [`inflate_within`]).
pub const MAX_BLOCK_RAW: u64 = 4 * BLOCK_SPLIT_RAW;
/// What a decode may take for one block when its caller gives no budget.
pub const DEFAULT_DECODE_BYTES: u64 = 256 << 20;
/// The DEFLATE level every block is written at, fixed so that two builds of one source
/// produce the same bytes.
pub const DEFLATE_LEVEL: u32 = 6;

thread_local! {
    /// One compressor per level and thread, reset for each use: a fresh one zeroes about 300 KiB,
    /// which dwarfs the work of compressing the few dozen bytes of a small block. The output of a
    /// reset compressor is the same as a new one's.
    static ENCODERS: RefCell<Vec<(u32, Compress)>> = const { RefCell::new(Vec::new()) };
}

/// Raw DEFLATE (no header) of `raw` at `level`.
pub fn deflate(level: u32, raw: &[u8]) -> Vec<u8> {
    ENCODERS.with(|encoders| {
        let mut encoders = encoders.borrow_mut();
        let at = match encoders.iter().position(|(l, _)| *l == level) {
            Some(at) => {
                encoders[at].1.reset();
                at
            }
            None => {
                encoders.push((level, Compress::new(Compression::new(level), false)));
                encoders.len() - 1
            }
        };
        let enc = &mut encoders[at].1;
        let mut out = Vec::with_capacity(raw.len() / 2 + 64);
        loop {
            let used = enc.total_in() as usize;
            let status = enc
                .compress_vec(&raw[used..], &mut out, FlushCompress::Finish)
                .expect("compressing to a Vec cannot fail");
            if status == Status::StreamEnd {
                return out;
            }
            out.reserve(out.capacity().max(64));
        }
    })
}

/// DEFLATE-compresses `raw`; returns the compressed bytes and their CRC32.
pub fn compress(raw: &[u8]) -> (Vec<u8>, u32) {
    let data = deflate(DEFLATE_LEVEL, raw);
    let crc = crc32fast::hash(&data);
    (data, crc)
}

fn corrupt(what: &'static str) -> IndexError {
    IndexError::Corrupt { what, offset: 0 }
}

/// [`inflate_within`] with [`DEFAULT_DECODE_BYTES`].
pub fn inflate(data: &[u8], raw_len: u32, crc32: u32) -> Result<Vec<u8>, IndexError> {
    inflate_within(data, raw_len, crc32, DEFAULT_DECODE_BYTES)
}

/// Verifies the CRC of the compressed bytes, then inflates them, requiring exactly `raw_len`
/// bytes out. `raw_len` is checked against `MAX_BLOCK_RAW` and then `budget` (over it is
/// `BudgetExceeded`) before anything is read, so a bad length cannot size an allocation larger
/// than the budget; the output buffer is reserved at `raw_len + 1` and does not grow.
pub fn inflate_within(
    data: &[u8],
    raw_len: u32,
    crc32: u32,
    budget: u64,
) -> Result<Vec<u8>, IndexError> {
    if u64::from(raw_len) > MAX_BLOCK_RAW {
        return Err(corrupt("block raw length over the limit"));
    }
    if u64::from(raw_len) > budget {
        return Err(IndexError::BudgetExceeded {
            what: "inflated block",
        });
    }
    if crc32fast::hash(data) != crc32 {
        return Err(corrupt("block checksum mismatch"));
    }
    let raw_len = raw_len as usize;
    // `raw_len` is within the budget, so reserving it whole charges what is taken; one more byte
    // lets the read see the end without growing the buffer.
    let mut out = Vec::with_capacity(raw_len + 1);
    DeflateDecoder::new(data)
        .take(raw_len as u64 + 1)
        .read_to_end(&mut out)
        .map_err(|_| corrupt("block is not valid DEFLATE data"))?;
    if out.len() != raw_len {
        return Err(corrupt("block inflated to the wrong length"));
    }
    Ok(out)
}
