// SPDX-License-Identifier: MIT OR Apache-2.0
//! The committed `index_file` fuzz seeds are indexes of the generated fixtures and must open under
//! the current format: a format bump that leaves them behind turns the fuzz target into a test of
//! the version check alone. Regenerate them with `scripts/regen-index-seeds.sh`.
use std::fs;
use std::mem::offset_of;
use std::path::PathBuf;
use std::sync::Arc;

use rectilis_index::Index;
use rectilis_index::format::Header;
use rectilis_index::hash::content_hash;
use rectilis_index::model::CellId;

const MTIME: u64 = 1;

fn sources() -> Vec<(Vec<u8>, [u8; 16])> {
    let mut all: Vec<Vec<u8>> = Vec::new();
    for case in rectilis_fixtures::cases() {
        all.push(rectilis_fixtures::library_bytes(&case.library).unwrap());
    }
    for case in rectilis_fixtures::oasis_cases() {
        all.push(rectilis_fixtures::oasis_bytes(&case).unwrap());
    }
    for case in rectilis_fixtures::oasis_raw_cases() {
        all.push(case.bytes);
    }
    all.into_iter()
        .map(|b| {
            let h = content_hash(&b);
            (b, h)
        })
        .collect()
}

#[test]
fn every_committed_index_seed_opens() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fuzz/seeds/index_file");
    let sources = sources();
    let (mut opened, mut fine) = (0, 0);
    for entry in fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        let bytes = fs::read(&path).unwrap();
        let at = offset_of!(Header, source_hash);
        let hash: [u8; 16] = bytes[at..at + 16].try_into().unwrap();
        let (source, _) = sources
            .iter()
            .find(|s| s.1 == hash)
            .unwrap_or_else(|| panic!("{}: no fixture has its source hash", path.display()));
        let len = source.len() as u64;
        // The seed's own mtime is not the harness's; the header is rewritten the way it does.
        let mut patched = bytes.clone();
        patched[offset_of!(Header, source_mtime_ns)..][..8].copy_from_slice(&MTIME.to_le_bytes());
        let crc_at = offset_of!(Header, header_crc32);
        let crc = crc32fast::hash(&patched[..crc_at]);
        patched[crc_at..crc_at + 4].copy_from_slice(&crc.to_le_bytes());
        let (idx, _) = Index::from_bytes(
            Arc::new(patched),
            Arc::new(source.clone()),
            len,
            MTIME,
            None,
        )
        .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        for id in 0..idx.cell_count() {
            for n in 0..idx.tiles(CellId(id)).map_or(0, |t| t.len()) {
                fine += usize::from(idx.tile_fine_coverage(CellId(id), n).unwrap().is_some());
            }
        }
        opened += 1;
    }
    assert!(opened >= 10, "{opened} seeds");
    // The fuzzer needs a tile part with fine grids to reach the code that draws from them.
    assert!(fine >= 1, "no seed has a fine coverage blob");
}
