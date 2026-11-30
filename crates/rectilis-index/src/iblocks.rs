// SPDX-License-Identifier: MIT OR Apache-2.0
//! Instance blocks: up to `INSTANCES_PER_BLOCK` instances of one cell, compressed together.
//!
//! Per instance: the child id shifted left once, with bit 0 set when the instance has
//! properties, as a varint; a flags byte (bit 0 mirror, bits 1-2 repetition kind
//! with 0 none, 1 grid, 2 explicit, bit 3 the angle is a quarter turn with bits 4-5 the quadrant,
//! bit 6 the magnification differs from 1, bit 7 the instance continues the one before it, see
//! `Instance::continues`); the angle as an `f64` when bit 3 is clear; the
//! magnification as an `f64` when bit 6 is set; the position as zigzag deltas from the previous
//! instance (wrapping); then the repetition body as in tiles, and the `PropertyRef` as a
//! varint when it has one.
use rectilis_geom::Point;

use crate::blocks::{
    BLOCK_SPLIT_RAW, DEFAULT_DECODE_BYTES, MAX_BLOCK_RAW, MAX_RECORD_DECODED, compress,
    inflate_within,
};
use crate::error::IndexError;
use crate::model::{CellId, Control, Instance, Placement, Rep};
use crate::tiles::{charge, put_rep_body, read_property_ref, read_rep_body};
use crate::varint::{ByteReader, put_svarint, put_uvarint};

/// How many instances a block holds, unless its raw bytes or its decoded size reach
/// their own limits first.
pub const INSTANCES_PER_BLOCK: usize = 64;

thread_local! {
    static INFLATED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// How many instance blocks this thread has inflated. Only for tests.
#[doc(hidden)]
pub fn blocks_inflated() -> u64 {
    INFLATED.with(std::cell::Cell::get)
}

const QUARTER_TURNS: [f64; 4] = [0.0, 90.0, 180.0, 270.0];

fn quadrant(angle: f64) -> Option<u8> {
    QUARTER_TURNS
        .iter()
        .position(|q| q.to_bits() == angle.to_bits())
        .map(|i| i as u8)
}

/// What an instance takes once a reader has decoded it: the `Instance` and the offsets of an
/// explicit repetition, 16 bytes each.
pub fn decoded_size(i: &Instance) -> u64 {
    let offsets = match &i.rep {
        Some(Rep::Explicit(o)) => o.len() as u64,
        _ => 0,
    };
    size_of::<Instance>() as u64 + offsets * size_of::<Point>() as u64
}

/// Whether an instance encoding to `size` bytes and decoding to `decoded` may join a block
/// already holding `count` instances, `raw_len` raw bytes and `decoded_len` decoded bytes. An
/// empty block takes any instance up to `MAX_BLOCK_RAW` raw and `MAX_RECORD_DECODED` decoded
/// (over that it is `BudgetExceeded`; the build cuts a long repetition into pieces well under
/// both); a non-empty one refuses, with `Ok(false)`, an instance that would pass
/// `INSTANCES_PER_BLOCK`, `BLOCK_SPLIT_RAW` or `MAX_RECORD_DECODED`.
pub fn admit(
    count: usize,
    raw_len: u64,
    size: u64,
    decoded_len: u64,
    decoded: u64,
) -> Result<bool, IndexError> {
    if size > MAX_BLOCK_RAW || decoded > MAX_RECORD_DECODED {
        return Err(IndexError::BudgetExceeded {
            what: "instance block",
        });
    }
    Ok(count == 0
        || (count < INSTANCES_PER_BLOCK
            && raw_len.saturating_add(size) <= BLOCK_SPLIT_RAW
            && decoded_len.saturating_add(decoded) <= MAX_RECORD_DECODED))
}

#[derive(Debug)]
/// One block of instances, compressed and ready to be written.
pub struct EncodedBlock {
    /// The compressed bytes.
    pub data: Vec<u8>,
    /// How many bytes they inflate to.
    pub raw_len: u32,
    /// A CRC32 over the compressed bytes.
    pub crc32: u32,
    /// How many instances the block holds.
    pub count: u32,
    /// What the block takes once decoded; see [`decoded_size`].
    pub decoded: u32,
}

#[derive(Default)]
/// Instances encoded one at a time into a block, each coordinate a delta from the one
/// before.
pub struct BlockEncoder {
    raw: Vec<u8>,
    count: usize,
    /// What the instances take once decoded; see [`decoded_size`].
    decoded: u64,
    prev: (i64, i64),
}

impl BlockEncoder {
    /// An encoder holding nothing.
    pub fn new() -> BlockEncoder {
        BlockEncoder::default()
    }

    /// Adds an instance. `Ok(false)` (nothing pushed) when the block already holds
    /// `INSTANCES_PER_BLOCK` instances or would pass `BLOCK_SPLIT_RAW`; an instance too large for
    /// any block is `BudgetExceeded`.
    pub fn push(&mut self, i: &Instance) -> Result<bool, IndexError> {
        if self.count >= INSTANCES_PER_BLOCK {
            return Ok(false);
        }
        let mut one = Vec::with_capacity(32);
        let p = &i.placement;
        put_uvarint(
            &mut one,
            u64::from(i.child.0) << 1 | u64::from(i.properties.is_some()),
        );
        let quarter = quadrant(p.angle_deg);
        let mut flags = u8::from(p.mirror_x);
        flags |= match &i.rep {
            None => 0,
            Some(Rep::Grid { .. }) => 1 << 1,
            Some(Rep::Explicit(_)) => 2 << 1,
        };
        if let Some(q) = quarter {
            flags |= 1 << 3 | q << 4;
        }
        let has_mag = p.magnification.to_bits() != 1.0f64.to_bits();
        if has_mag {
            flags |= 1 << 6;
        }
        if i.continues {
            flags |= 1 << 7;
        }
        one.push(flags);
        if quarter.is_none() {
            one.extend_from_slice(&p.angle_deg.to_le_bytes());
        }
        if has_mag {
            one.extend_from_slice(&p.magnification.to_le_bytes());
        }
        put_svarint(&mut one, p.at.x.wrapping_sub(self.prev.0));
        put_svarint(&mut one, p.at.y.wrapping_sub(self.prev.1));
        if let Some(rep) = &i.rep {
            put_rep_body(&mut one, rep);
        }
        if let Some(r) = i.properties {
            put_uvarint(&mut one, u64::from(r.0));
        }

        let decoded = decoded_size(i);
        if !admit(
            self.count,
            self.raw.len() as u64,
            one.len() as u64,
            self.decoded,
            decoded,
        )? {
            return Ok(false);
        }
        self.raw.extend_from_slice(&one);
        self.count += 1;
        self.decoded += decoded;
        self.prev = (p.at.x, p.at.y);
        Ok(true)
    }

    /// How many instances have been pushed.
    pub fn len(&self) -> usize {
        self.count
    }

    /// Whether none have.
    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// The block, compressed.
    pub fn finish(self) -> EncodedBlock {
        let (data, crc32) = compress(&self.raw);
        EncodedBlock {
            data,
            raw_len: u32::try_from(self.raw.len()).unwrap_or(u32::MAX),
            crc32,
            count: self.count as u32,
            decoded: u32::try_from(self.decoded).unwrap_or(u32::MAX),
        }
    }
}

/// Verifies, inflates and decodes `count` instances, handing each to `sink` until it says
/// `Stop`. A child id at or above `cell_count` is `Corrupt`.
pub fn decode_instances(
    data: &[u8],
    raw_len: u32,
    crc32: u32,
    count: u32,
    cell_count: u32,
    sink: &mut dyn FnMut(Instance) -> Control,
) -> Result<(), IndexError> {
    decode_instances_within(
        data,
        raw_len,
        crc32,
        count,
        cell_count,
        DEFAULT_DECODE_BYTES,
        sink,
    )
}

/// [`decode_instances`] taking at most `budget` bytes for the block: its inflated bytes (over the
/// budget is `BudgetExceeded` before anything is inflated), then the instances themselves and
/// the offsets of their explicit repetitions, all charged together because a sink may keep every
/// instance of the block, and each charged before it is reserved. A `count` over
/// `INSTANCES_PER_BLOCK`, which the writer never emits, is `Corrupt`.
pub fn decode_instances_within(
    data: &[u8],
    raw_len: u32,
    crc32: u32,
    count: u32,
    cell_count: u32,
    budget: u64,
    sink: &mut dyn FnMut(Instance) -> Control,
) -> Result<(), IndexError> {
    INFLATED.with(|c| c.set(c.get() + 1));
    let raw = inflate_within(data, raw_len, crc32, budget)?;
    let mut left = budget - u64::from(raw_len);
    let mut r = ByteReader::new(&raw);
    if count as usize > INSTANCES_PER_BLOCK {
        return Err(r.corrupt("instance count over the block limit"));
    }
    // An instance takes at least four bytes, so a larger count cannot be honest.
    if u64::from(count) * 4 > r.remaining() as u64 {
        return Err(r.corrupt("instance count exceeds block size"));
    }
    charge(
        &mut left,
        count as usize,
        size_of::<Instance>(),
        "decoded instances",
    )?;
    let mut prev = Point::new(0, 0);
    for _ in 0..count {
        let head = r.uvarint()?;
        let child = u32::try_from(head >> 1)
            .ok()
            .filter(|&c| c < cell_count)
            .ok_or_else(|| r.corrupt("instance child out of range"))?;
        let flags = r.u8()?;
        let continues = flags & 0x80 != 0;
        let angle_deg = if flags & 1 << 3 != 0 {
            QUARTER_TURNS[usize::from(flags >> 4 & 3)]
        } else {
            if flags >> 4 & 3 != 0 {
                return Err(r.corrupt("unknown instance flags"));
            }
            r.f64()?
        };
        let magnification = if flags & 1 << 6 != 0 { r.f64()? } else { 1.0 };
        let dx = r.svarint()?;
        let dy = r.svarint()?;
        prev = Point::new(prev.x.wrapping_add(dx), prev.y.wrapping_add(dy));
        let rep = match flags >> 1 & 3 {
            0 => None,
            1 => Some(read_rep_body(&mut r, false, &mut left)?),
            2 => Some(read_rep_body(&mut r, true, &mut left)?),
            _ => return Err(r.corrupt("unknown instance repetition kind")),
        };
        let properties = if head & 1 != 0 {
            Some(read_property_ref(&mut r)?)
        } else {
            None
        };
        let instance = Instance {
            child: CellId(child),
            placement: Placement {
                at: prev,
                mirror_x: flags & 1 != 0,
                angle_deg,
                magnification,
            },
            rep,
            continues,
            properties,
        };
        if sink(instance) == Control::Stop {
            return Ok(());
        }
    }
    Ok(())
}
