// SPDX-License-Identifier: MIT OR Apache-2.0
#![no_main]

use libfuzzer_sys::fuzz_target;
use rectilis_gds::{FlattenOptions, flatten, top_structures};
use rectilis_oasis::{ConvertOptions, ReadOptions, parse_oasis, to_gds_library};

fuzz_target!(|data: &[u8]| {
    // Kept for forward compatibility: new ReadOptions fields keep this target compiling.
    #[allow(clippy::needless_update)]
    let read = ReadOptions {
        max_inflated_bytes: 64 << 20,
        verify_validation: false,
        // Tighter than the defaults so a 2 GB rss limit is not hit by the harness itself.
        max_model_bytes: 16 << 20,
        // A small window, so CBLOCK refills and grows are exercised on small inputs.
        max_record_bytes: 1 << 12,
        ..Default::default()
    };
    let Ok(lib) = parse_oasis(data, &read) else {
        return;
    };
    let convert = ConvertOptions {
        max_elements: 100_000,
        max_points: 1_000_000,
        max_string_bytes: 16 << 20,
        ..Default::default()
    };
    let Ok(gds) = to_gds_library(&lib, &convert) else {
        return;
    };

    // Kept for forward compatibility: new FlattenOptions fields keep this target compiling.
    #[allow(clippy::needless_update)]
    let opts = FlattenOptions {
        max_depth: 16,
        round_segments: 8,
        max_shapes: 100_000,
        max_instances: 1_000_000,
        max_points: 1_000_000,
        ..Default::default()
    };
    if let Some(top) = top_structures(&gds).first() {
        let _ = flatten(&gds, top, &opts);
    }
});
