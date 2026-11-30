// SPDX-License-Identifier: MIT OR Apache-2.0
#![no_main]

use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use libfuzzer_sys::fuzz_target;
use rectilis_index::build::IndexOptions;
use rectilis_index::build_index;

/// Every generated fixture, GDSII and OASIS: the sources the input mutates.
fn sources() -> &'static [Vec<u8>] {
    static SOURCES: OnceLock<Vec<Vec<u8>>> = OnceLock::new();
    SOURCES.get_or_init(|| {
        let mut all: Vec<Vec<u8>> = Vec::new();
        for case in rectilis_fixtures::cases() {
            all.push(rectilis_fixtures::library_bytes(&case.library).expect("serialising to a Vec"));
        }
        for case in rectilis_fixtures::oasis_cases() {
            all.push(rectilis_fixtures::oasis_bytes(&case).expect("serialising to a Vec"));
        }
        for case in rectilis_fixtures::oasis_raw_cases() {
            all.push(case.bytes);
        }
        all
    })
}

fn scratch() -> PathBuf {
    static N: AtomicU64 = AtomicU64::new(0);
    std::env::temp_dir().join(format!(
        "rectilis-fuzz-build-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ))
}

// The input is a fixture number, option flags and then pairs of (position, byte) patched into
// the fixture: a source that parses, or nearly, with extreme coordinates, odd angles and
// magnifications and repetitions near their limits. Building it may fail; it may not panic, and
// whatever it builds has to open.
fuzz_target!(|data: &[u8]| {
    let [pick, flags, patches @ ..] = data else {
        return;
    };
    let all = sources();
    let mut bytes = all[usize::from(*pick) % all.len()].clone();
    for p in patches.as_chunks::<5>().0 {
        let at = u32::from_le_bytes([p[0], p[1], p[2], p[3]]) as usize;
        let len = bytes.len().max(1);
        if let Some(b) = bytes.get_mut(at % len) {
            *b = p[4];
        }
    }
    let dir = scratch();
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let source = dir.join("layout.bin");
    let index = dir.join("layout.rctidx");
    if std::fs::write(&source, &bytes).is_ok() {
        let opts = IndexOptions {
            // Tile everything or nothing but the biggest, in small leaves, on two threads.
            tile_all: flags & 1 != 0,
            tile_threshold_shapes: if flags & 2 != 0 { 2 } else { 65_536 },
            leaf_target_shapes: 8,
            threads: 2,
            memory_budget: if flags & 4 != 0 { 16 << 20 } else { 256 << 20 },
            ..IndexOptions::default()
        };
        if build_index(&source, &index, &opts, &mut |_| {}).is_ok() {
            let _ = rectilis_index::Index::open(&index, &source).expect("a built index opens");
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
});
