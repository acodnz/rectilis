// SPDX-License-Identifier: MIT OR Apache-2.0
//! Publishing moves the section files into the index from their tails, so the disk held stays at
//! the size of the data. Sampled the way the benchmarks sample it, by the blocks the files
//! occupy, there is no moment at which both copies exist; sampled by apparent size, there is,
//! because the index file's length jumps to the end of the section on the first write.
#![cfg(unix)]

use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use rectilis_index::format::{HeaderFields, SourceKind, TileRecord};
use rectilis_index::writer::IndexWriter;
use zerocopy::FromZeros;

/// `(allocated bytes, apparent bytes)` of every file under `dir`, directories included.
fn disk(dir: &Path) -> (u64, u64) {
    let (mut blocks, mut apparent) = (0, 0);
    let Ok(entries) = std::fs::read_dir(dir) else {
        return (0, 0);
    };
    // Files before directories: the index sits beside the work directory, and the work directory
    // loses what the index gains, so reading it second can only undercount while a move goes on.
    let mut entries: Vec<_> = entries.flatten().collect();
    entries.sort_by_key(|e| e.path().is_dir());
    for e in entries {
        let Ok(m) = std::fs::symlink_metadata(e.path()) else {
            continue;
        };
        if m.is_dir() {
            let (b, a) = disk(&e.path());
            blocks += b;
            apparent += a;
        } else {
            blocks += m.blocks() * 512;
            apparent += m.len();
        }
    }
    (blocks, apparent)
}

fn header() -> HeaderFields {
    HeaderFields {
        source_kind: SourceKind::Oasis,
        strict: true,
        cblock: false,
        gzip: false,
        tile_all: true,
        source_len: 0,
        source_mtime_ns: 0,
        source_hash: [0; 16],
        meters_per_dbu: 1e-9,
        user_units_per_dbu: 0.001,
        tool_version: "rectilis-test 1".to_owned(),
        build_unix_secs: 0,
        untiled_record_decoded: 0,
        untiled_cell_decoded: 0,
    }
}

#[test]
fn publishing_holds_the_data_once_by_allocated_blocks() {
    const TILE: usize = 256 << 10;
    const TILES: usize = 1024;
    let payload = (TILE * TILES) as u64;
    let dir = tempfile::tempdir().unwrap();
    let work = dir.path().join("work");
    std::fs::create_dir(&work).unwrap();

    let mut w = IndexWriter::create(&work).unwrap();
    // Bytes that do not compress or repeat, so no file system can share or squeeze them.
    let mut x = 0x9e37_79b9_7f4a_7c15u64;
    let tile: Vec<u8> = (0..TILE)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x as u8
        })
        .collect();
    for _ in 0..TILES {
        w.push_tile(TileRecord::new_zeroed(), &tile);
    }

    let out = dir.path().join("index.tmp");
    let stop = AtomicBool::new(false);
    let (mut peak_blocks, mut peak_apparent) = (0, 0);
    let len = std::thread::scope(|s| {
        let sampler = s.spawn(|| {
            let (mut pb, mut pa) = (0, 0);
            while !stop.load(Ordering::Relaxed) {
                let (b, a) = disk(dir.path());
                pb = pb.max(b);
                pa = pa.max(a);
                std::thread::sleep(Duration::from_millis(1));
            }
            (pb, pa)
        });
        let len = w.publish(&header(), &out).unwrap();
        stop.store(true, Ordering::Relaxed);
        (peak_blocks, peak_apparent) = sampler.join().unwrap();
        len
    });

    assert!(len >= payload);
    eprintln!(
        "payload {payload}, index {len}, peak allocated {peak_blocks}, peak apparent {peak_apparent}"
    );
    // The sampler reads the files one after the other while the move goes on: a few chunks
    // (4 MiB each) of slack, besides a twentieth for block rounding and the tables.
    let slack = payload / 20 + (32 << 20);
    assert!(
        peak_blocks <= len + slack,
        "publishing held {peak_blocks} bytes of blocks for {len} bytes of index"
    );
    // The index is fully allocated once published.
    let (blocks, _) = disk(dir.path());
    assert!(blocks <= len + (1 << 20), "{blocks} blocks left for {len}");
}
