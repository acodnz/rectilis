// SPDX-License-Identifier: MIT OR Apache-2.0
#![no_main]

use libfuzzer_sys::fuzz_target;
use rectilis_oasis::{NameTables, OasisStream, ReadOptions, StreamItem};

fuzz_target!(|data: &[u8]| {
    // Kept for forward compatibility: new ReadOptions fields keep this target compiling.
    #[allow(clippy::needless_update)]
    let read = ReadOptions {
        // Small caps keep an inflation bomb cheap to reject, which is what makes the target fast
        // enough to be worth running: the defaults let each mutated input inflate to megabytes.
        max_inflated_bytes: 4 << 20,
        inflate_base: 256 << 10,
        max_inflation_ratio: 64,
        max_record_bytes: 4 << 20,
        verify_validation: false,
        ..Default::default()
    };
    let Ok((mut stream, _start)) = OasisStream::open(data, &read) else {
        return;
    };
    let mut names = NameTables::new();
    // Every item consumes input, so the loop ends; the cap keeps one input from running long.
    for _ in 0..100_000 {
        match stream.next() {
            Ok(Some(StreamItem::Name(e))) => {
                if names.add(&e).is_err() {
                    return;
                }
            }
            Ok(Some(StreamItem::End { .. })) | Ok(None) | Err(_) => return,
            Ok(Some(_)) => {}
        }
    }
});
