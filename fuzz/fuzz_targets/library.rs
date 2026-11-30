// SPDX-License-Identifier: MIT OR Apache-2.0
#![no_main]

use libfuzzer_sys::fuzz_target;
use rectilis_gds::{FlattenOptions, flatten, parse_library, scan_structures, top_structures};

fuzz_target!(|data: &[u8]| {
    let Ok(lib) = parse_library(data) else { return };
    let (_, spans) = scan_structures(data).expect("scan must succeed when parse succeeds");
    let parsed: Vec<&str> = lib.structures.iter().map(|s| s.name.as_str()).collect();
    let scanned: Vec<&str> = spans.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(
        parsed, scanned,
        "parse and scan disagree on structure names"
    );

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
    if let Some(top) = top_structures(&lib).first() {
        let _ = flatten(&lib, top, &opts);
    }
});
