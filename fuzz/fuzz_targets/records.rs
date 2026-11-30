// SPDX-License-Identifier: MIT OR Apache-2.0
#![no_main]

use libfuzzer_sys::fuzz_target;
use rectilis_gds::records;

fuzz_target!(|data: &[u8]| {
    for rec in records(data) {
        let Ok(rec) = rec else { break };
        let _ = rec.i16s();
        let _ = rec.u16s();
        let _ = rec.i32s();
        let _ = rec.real8s();
        let _ = rec.ascii();
        let _ = rec.bits();
    }
});
