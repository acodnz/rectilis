// SPDX-License-Identifier: MIT OR Apache-2.0
#![no_main]

use libfuzzer_sys::fuzz_target;
use rectilis_index::blocks::compress;
use rectilis_index::iblocks::{INSTANCES_PER_BLOCK, decode_instances_within};
use rectilis_index::model::Control;
use rectilis_index::tiles::decode_tile_within;

/// Most items handed to a sink before it stops the decode; a block that declares more is lying
/// about what its few bytes can hold, and this only bounds the harness's own time.
const MAX_ITEMS: u32 = 1_000_000;

/// What a decode may take for a block: the harness's memory, not a query's, so a stream whose
/// records decode to more than this is refused instead of exhausting it.
const BUDGET: u64 = 32 << 20;

fuzz_target!(|data: &[u8]| {
    // The first half is a raw tile stream and the second a raw instance block. The harness
    // compresses both and supplies matching lengths and checksums, so the mutations reach the
    // record decoders instead of stopping at the framing. The first byte of the second half
    // gives the cell count and the next four the declared instance count.
    let (tiles, blocks) = data.split_at(data.len() / 2);

    let (z, crc) = compress(tiles);
    let mut seen = 0u32;
    let _ = decode_tile_within(
        &z,
        tiles.len() as u32,
        crc,
        BUDGET,
        &|id| Ok(format!("s{id}")),
        &mut |_| {
            seen += 1;
            if seen >= MAX_ITEMS {
                Control::Stop
            } else {
                Control::Continue
            }
        },
    );

    let [cells, c0, c1, c2, c3, rest @ ..] = blocks else {
        return;
    };
    let count = u32::from_le_bytes([*c0, *c1, *c2, *c3]) % (INSTANCES_PER_BLOCK as u32 + 1);
    let (z, crc) = compress(rest);
    let mut seen = 0u32;
    let _ = decode_instances_within(
        &z,
        rest.len() as u32,
        crc,
        count,
        u32::from(*cells) + 1,
        BUDGET,
        &mut |_| {
            seen += 1;
            if seen >= MAX_ITEMS {
                Control::Stop
            } else {
                Control::Continue
            }
        },
    );
});
