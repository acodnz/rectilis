// SPDX-License-Identifier: MIT OR Apache-2.0
#![no_main]

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use libfuzzer_sys::fuzz_target;
use rectilis_index::model::{CancelFlag, Control};
use rectilis_index::query::{Query, QueryEvent, QueryOptions};
use rectilis_index::skeleton::{Skeleton, SkeletonOptions};

/// Each input gets its own file: a skeleton maps its source, and a decode asked for by a query
/// may still be reading it when the next input arrives, so a file is never rewritten in place.
static NEXT: AtomicU64 = AtomicU64::new(0);

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

// What the viewer does with an untrusted file before it has an index: open the skeleton, run
// the prepass, and answer the flat preview of every top cell. Everything may fail; nothing may
// panic or run away.
fuzz_target!(|data: &[u8]| {
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let scratch = Scratch(
        std::env::temp_dir().join(format!("rectilis-fuzz-skeleton-{}-{n}", std::process::id())),
    );
    if std::fs::write(&scratch.0, data).is_err() {
        return;
    }
    let opts = SkeletonOptions {
        memory_budget: 64 << 20,
        threads: 2,
        cell_bytes: 1 << 20,
        total_bytes: 16 << 20,
        ..SkeletonOptions::default()
    };
    let Ok(sk) = Skeleton::open(&scratch.0, &opts) else {
        return;
    };
    let _ = sk.prepass(&CancelFlag::new(), &mut |_| {});
    let query = QueryOptions {
        max_instances: 100_000,
        ..QueryOptions::default()
    };
    let snap = sk.snapshot();
    for &top in snap.top_cells() {
        let _ = sk.query(&Query::flat(top), &query, None, &mut |_: QueryEvent| {
            Control::Continue
        });
    }
    drop(sk);
    drop(scratch);
});
